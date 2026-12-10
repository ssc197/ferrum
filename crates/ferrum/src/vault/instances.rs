//! Instances: Add Instance (a Quick Input flow with the secret prompts), Save and Test with
//! Save Anyway / Edit / Cancel, Edit, Replace Keys, Restore and Forget Previous Keys.
//!
//! * Every flow that touches keys waits for the vault first ([`with_vault`]); each prompt
//!   opens only after the one before it was accepted, so no secret prompt ever replaces
//!   another.
//! * A typed value goes from its secret prompt into the flow's [`Draft`] and from there,
//!   moved, into `Command::SaveInstance`. With Save and Test the service keeps the values as
//!   the pending save while the test runs: this side keeps none (the Edit button's flow
//!   starts again with the names and the plain values only). A cancelled flow drops its
//!   draft, and with it the values (wiped on drop).
//! * Nothing here shows a value: prompts paint dots, messages name fields and references.

use super::unlock::with_vault;
use super::{fail, send, st};
use crate::agent::customize::progress;
use crate::modal::Modal;
use crate::notify::Level;
use crate::quick_input::QuickItem;
use crate::workbench::Workbench;
use ferrum_vault::seal;
use ferrum_vault::model::{Instance, LastTest, Reference, Template, check_project_name, looks_like_a_key, normalise_name, project_name_byte};
use ferrum_vault::secret::{SecretValue, check_secret_value};
use ferrum_vault::service::{Command, Failure, Outcome, Snapshot};
use ferrum_gfx::Cx;
use serde_json::Value;
use std::collections::BTreeMap;

/// The project pick's last item.
const NEW_PROJECT: &str = "New project...";
/// The project name step again, after text that looks like a key (form fix): emptied, and
/// where the key goes.
pub const KEY_AS_PROJECT: &str = "That looks like a key. This box is the project's name (for example catalog). The key is asked for in a later step.";
const SAVE_AND_TEST: &str = "Save and Test";
const SAVE: &str = "Save";
const CANCEL: &str = "Cancel";
const DONE: &str = "Done";
/// The detail of the dialog after a failed Save and Test.
pub const NOTHING_SAVED: &str = "Nothing was saved yet.";
/// What a Quick Input flow's save refused as stale says: the sentence the
/// service gives is written for forms (Close it and open it again); a flow has no form to close.
pub const FLOW_STALE: &str = "The settings of this connection changed while this step was open. Nothing was saved; start again.";
/// The key of a row's note in the view's notes: this prefix and the row key.
const NOTE_PREFIX: &str = "vault.note:";

/// What a flow does once it has the keys.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Plain values, variables, then Save and Test / Save / Cancel.
    Add,
    /// Replace Keys of one environment: saved at once, the old keys kept as previous.
    Replace,
    /// Replace Keys of a project: as `Replace`, then the project's environments again.
    ReplaceInProject,
}

/// A flow's answers so far. Holds typed values: never logged, never dumped, dropped (and
/// wiped) when the flow ends.
struct Draft {
    mode: Mode,
    template: String,
    /// None: not asked yet; `Some(None)`: the template has no projects.
    project: Option<Option<String>>,
    /// The project's display name ("Catalog").
    label: Option<String>,
    environment: Option<String>,
    secrets: Vec<(String, SecretValue)>,
    plain: BTreeMap<String, String>,
    plain_asked: usize,
    vars: BTreeMap<String, String>,
    vars_asked: usize,
    /// The instance as the flow first read it from the snapshot (None: there was none). The
    /// save starts from it, never from a later snapshot, and carries its digest
    /// (`based_on`): the service refuses it unless it is the sealed copy's entry.
    start: Option<Instance>,
    /// The plain values and variables were taken from the instance (or a former attempt).
    loaded: bool,
}

impl Draft {
    fn new(mode: Mode, template: &str) -> Draft {
        Draft {
            mode,
            template: template.to_string(),
            project: None,
            label: None,
            environment: None,
            secrets: Vec::new(),
            plain: BTreeMap::new(),
            plain_asked: 0,
            vars: BTreeMap::new(),
            vars_asked: 0,
            start: None,
            loaded: false,
        }
    }

    /// A draft for the instance `r` (template, project and environment answered).
    fn at(mode: Mode, r: &Reference) -> Draft {
        let mut d = Draft::new(mode, &r.template);
        d.project = Some(r.project.clone());
        d.environment = Some(r.environment.clone());
        d
    }
}

/// The model's message as a sentence: its first letter capitalised.
fn sentence(m: &str) -> String {
    let mut c = m.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// The key of the command's arguments, else the selected row.
fn key_arg(wb: &Workbench, a: &Value) -> Option<String> {
    a.get("key").and_then(Value::as_str).map(str::to_string).or_else(|| wb.agent.custom.vault.tree.selected.clone())
}

/// A command's answer: a failure is shown; success shows itself in the next snapshot.
fn shown(wb: &mut Workbench, _cx: &mut Cx, r: Result<Outcome, Failure>) {
    if let Err(f) = r {
        flow_fail(wb, &f);
    }
}

/// A failure of a Quick Input flow's command: the form's stale sentence becomes [`FLOW_STALE`].
fn flow_fail(wb: &mut Workbench, f: &Failure) {
    if f.message == ferrum_vault::service::FORM_STALE {
        fail(wb, &Failure { code: f.code, message: FLOW_STALE.to_string() });
    } else {
        fail(wb, f);
    }
}

/// The display name of a project of `template` (its instances' label, else its name).
fn project_label(snap: &Snapshot, template: &str, project: &str) -> Option<String> {
    snap.connections.instances_of(template).filter(|i| i.project.as_deref() == Some(project)).find_map(|i| i.label.clone())
}

fn has_keys(snap: &Snapshot, r: &Reference) -> bool {
    snap.connections.instance(r).is_some_and(|i| !i.fields_set.is_empty())
}

// --- Add Instance ---------------------------------------------------------------------------

/// `vault.addInstance {"key"?, "template"?, "project"?, "environment"?}`: the vault
/// first, then each step not answered by an argument.
fn add(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let arg = |k: &str| a.get(k).and_then(Value::as_str).map(str::to_string);
    let (mut template, mut project, mut environment) = (None, None, None);
    match arg("key") {
        Some(k) if k.starts_with("t:") => template = k.get(2..).map(str::to_string),
        Some(k) if k.starts_with("p:") => {
            if let Some((t, p)) = k[2..].split_once('/') {
                (template, project) = (Some(t.to_string()), Some(p.to_string()));
            }
        }
        Some(k) if k.starts_with("i:") => {
            if let Ok(r) = Reference::parse(&k[2..]) {
                (template, project, environment) = (Some(r.template), r.project, Some(r.environment));
            }
        }
        _ => {}
    }
    template = arg("template").or(template);
    project = arg("project").or(project);
    environment = arg("environment").or(environment);
    with_vault(wb, cx, move |wb, _cx| {
        let Some(snap) = st(wb).snap.clone() else { return };
        let Some(t) = template else {
            pick_template(wb, &snap, project, environment);
            return;
        };
        let mut d = Draft::new(Mode::Add, &t);
        d.environment = environment;
        if let Some(p) = project
            && !set_project(wb, &snap, &mut d, &p)
        {
            return;
        }
        step(wb, d);
    });
}

/// Answer the project step with `typed` (a name, or a display name to normalise). False:
/// the name is refused (and said so).
fn set_project(wb: &mut Workbench, snap: &Snapshot, d: &mut Draft, typed: &str) -> bool {
    let has_projects = snap.connections.template(&d.template).is_some_and(|t| t.has_projects);
    if !has_projects {
        d.project = Some(None);
        return true;
    }
    let name = normalise_name(typed);
    if looks_like_a_key(typed, 64, project_name_byte) {
        wb.notify(Level::Error, KEY_AS_PROJECT);
        return false;
    }
    if let Err(e) = check_project_name(&name) {
        wb.notify(Level::Error, &sentence(&e.0));
        return false;
    }
    d.label = project_label(snap, &d.template, &name).or_else(|| Some(typed.trim().to_string()));
    d.project = Some(Some(name));
    true
}

fn pick_template(wb: &mut Workbench, snap: &Snapshot, project: Option<String>, environment: Option<String>) {
    let items: Vec<QuickItem> = snap
        .connections
        .templates
        .iter()
        .map(|t| QuickItem { label: t.name.clone(), description: t.description.clone(), id: t.name.clone(), ..QuickItem::default() })
        .collect();
    if items.is_empty() {
        wb.notify(Level::Info, "There are no connection templates. Add one first.");
        return;
    }
    super::pick(wb, "Add an instance of", items, move |wb, _cx, it| {
        let Some(snap) = st(wb).snap.clone() else { return };
        let mut d = Draft::new(Mode::Add, &it.id);
        d.environment = environment;
        if let Some(p) = project
            && !set_project(wb, &snap, &mut d, &p)
        {
            return;
        }
        step(wb, d);
    });
}

/// The next step of a flow: the first question not answered yet, else its end.
fn step(wb: &mut Workbench, mut d: Draft) {
    let Some(snap) = st(wb).snap.clone() else { return };
    let Some(t) = snap.connections.template(&d.template).cloned() else {
        wb.notify(Level::Error, &format!("The template '{}' no longer exists.", d.template));
        return;
    };
    let Some(project) = d.project.clone() else {
        if t.has_projects {
            pick_project(wb, &snap, d);
        } else {
            d.project = Some(None);
            step(wb, d);
        }
        return;
    };
    let Some(environment) = d.environment.clone() else {
        pick_environment(wb, &snap, &t, project.as_deref(), "Environment", false, move |wb, env| {
            d.environment = Some(env.to_string());
            step(wb, d);
        });
        return;
    };
    let r = match Reference::new(&t.name, project.as_deref(), &environment) {
        Ok(r) if t.environment(&environment).is_some() => r,
        Ok(_) => {
            wb.notify(Level::Error, &format!("{} has no such environment.", t.name));
            return;
        }
        Err(e) => {
            wb.notify(Level::Error, &sentence(&e.0));
            return;
        }
    };
    // Replace Keys of an environment without an instance yet: it is added (its plain values
    // and variables are asked too, then Save and Test / Save / Cancel)
    if d.mode != Mode::Add && snap.connections.instance(&r).is_none() {
        d.mode = Mode::Add;
    }
    if !d.loaded {
        if let Some(i) = snap.connections.instance(&r) {
            d.plain = i.plain.clone();
            d.vars = i.vars.clone();
        }
        d.start = snap.connections.instance(&r).cloned();
        d.loaded = true;
    }
    let secret_fields = t.secret_fields();
    if let Some(f) = secret_fields.get(d.secrets.len()).map(|f| f.to_string()) {
        super::secret_prompt(wb, &format!("{f} for {r}"), Some(check_secret_value), move |wb, _cx, v| {
            d.secrets.push((f, v));
            step(wb, d);
        });
        return;
    }
    if d.mode != Mode::Add {
        let project = d.project.clone().flatten();
        let more = d.mode == Mode::ReplaceInProject;
        save(wb, &snap, d, &r, false);
        if more && let Some(p) = project {
            replace_in_project(wb, &snap, &t.name, &p);
        }
        return;
    }
    let plain_fields = t.plain_fields();
    if let Some(f) = plain_fields.get(d.plain_asked).map(|f| f.to_string()) {
        let initial = d.plain.get(&f).cloned().unwrap_or_default();
        super::prompt(wb, &format!("{f} for {r}"), &initial, Some(0..initial.chars().count()), move |wb, _cx, text| {
            let text = text.trim();
            if text.is_empty() {
                d.plain.remove(&f);
            } else {
                d.plain.insert(f, text.to_string());
            }
            d.plain_asked += 1;
            step(wb, d);
        });
        return;
    }
    if let Some(v) = t.vars.get(d.vars_asked).cloned() {
        let initial = d.vars.get(&v).cloned().unwrap_or_default();
        super::prompt(wb, &var_message(&v), &initial, Some(0..initial.chars().count()), move |wb, _cx, text| {
            set_var(&mut d.vars, v, &text);
            d.vars_asked += 1;
            step(wb, d);
        });
        return;
    }
    let mut items = Vec::new();
    if t.test.is_some() {
        items.push(item(SAVE_AND_TEST, SAVE_AND_TEST));
    }
    items.push(item(SAVE, SAVE));
    items.push(item(CANCEL, CANCEL));
    super::pick(wb, &format!("Save {r}"), items, move |wb, _cx, it| {
        let Some(snap) = st(wb).snap.clone() else { return };
        match it.id.as_str() {
            SAVE_AND_TEST => save(wb, &snap, d, &r, true),
            SAVE => save(wb, &snap, d, &r, false),
            _ => {}
        }
    });
}

fn item(label: &str, id: &str) -> QuickItem {
    QuickItem { label: label.to_string(), id: id.to_string(), ..QuickItem::default() }
}

/// The prompt of a variable.
fn var_message(v: &str) -> String {
    format!("{v} (optional, not secret: shown in the UI and given to the agent)")
}

/// A variable's answer: empty removes it.
fn set_var(vars: &mut BTreeMap<String, String>, v: String, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        vars.remove(&v);
    } else {
        vars.insert(v, text.to_string());
    }
}

/// The projects of the draft's template, then "New project...".
fn pick_project(wb: &mut Workbench, snap: &Snapshot, d: Draft) {
    let mut names: Vec<&str> = snap.connections.instances_of(&d.template).filter_map(|i| i.project.as_deref()).collect();
    names.sort_unstable();
    names.dedup();
    let mut items: Vec<QuickItem> = names
        .iter()
        .map(|p| {
            let label = project_label(snap, &d.template, p).unwrap_or_else(|| p.to_string());
            let description = if label == *p { String::new() } else { p.to_string() };
            QuickItem { label, description, id: format!("p:{p}"), ..QuickItem::default() }
        })
        .collect();
    items.push(item(NEW_PROJECT, ""));
    super::pick(wb, "Project", items, move |wb, _cx, it| {
        let Some(snap) = st(wb).snap.clone() else { return };
        let mut d = d;
        match it.id.strip_prefix("p:") {
            Some(p) => {
                d.label = project_label(&snap, &d.template, p);
                d.project = Some(Some(p.to_string()));
                step(wb, d);
            }
            None => ask_project_name(wb, d, "Project name", ""),
        }
    });
}

/// "Project name": the typed text is the label, its normal form the name. A refused name
/// asks again with the reason; text that looks like a key (form fix) is not put back.
fn ask_project_name(wb: &mut Workbench, d: Draft, message: &str, initial: &str) {
    super::prompt(wb, message, initial, Some(0..initial.chars().count()), move |wb, _cx, text| {
        let Some(snap) = st(wb).snap.clone() else { return };
        let mut d = d;
        let name = normalise_name(&text);
        // a key (by its shape, even when it is a valid name) is not put back
        if looks_like_a_key(&text, 64, project_name_byte) {
            ask_project_name(wb, d, KEY_AS_PROJECT, "");
            return;
        }
        if let Err(e) = check_project_name(&name) {
            ask_project_name(wb, d, &sentence(&e.0), text.trim());
            return;
        }
        d.label = project_label(&snap, &d.template, &name).or_else(|| Some(text.trim().to_string()));
        d.project = Some(Some(name));
        step(wb, d);
    });
}

/// A pick of the template's environments, in order ("has keys" on those that have keys in
/// `project`); with `done`, a last "Done" item that ends it.
fn pick_environment(
    wb: &mut Workbench,
    snap: &Snapshot,
    t: &Template,
    project: Option<&str>,
    placeholder: &str,
    done: bool,
    then: impl FnOnce(&mut Workbench, &str) + 'static,
) {
    let mut items: Vec<QuickItem> = t
        .environments
        .iter()
        .map(|e| {
            let keys = Reference::new(&t.name, project, &e.name).is_ok_and(|r| has_keys(snap, &r));
            QuickItem { label: e.name.clone(), description: if keys { "has keys".into() } else { String::new() }, id: e.name.clone(), ..QuickItem::default() }
        })
        .collect();
    if done {
        items.push(item(DONE, ""));
    }
    super::pick(wb, placeholder, items, move |wb, _cx, it| {
        if !it.id.is_empty() {
            then(wb, &it.id);
        }
    });
}

/// The instance a draft saves: the one the flow started from (its base URL, label, test) or a
/// new one.
fn instance_of(snap: &Snapshot, d: &Draft, r: &Reference) -> Instance {
    let mut i = d.start.clone().unwrap_or_else(|| Instance::new(r));
    if let Some(l) = d.label.clone() {
        i.label = Some(l);
    } else if i.label.is_none()
        && let Some(p) = &r.project
    {
        i.label = project_label(snap, &r.template, p);
    }
    if d.mode == Mode::Add {
        i.plain = d.plain.clone();
        i.vars = d.vars.clone();
    }
    if !d.secrets.is_empty() {
        // the last test was of the keys being replaced
        i.last_test = None;
    }
    i
}

/// Send the draft's `SaveInstance` (its values move into the command). With `test_first`
/// a failed test asks Save Anyway / Edit / Cancel.
fn save(wb: &mut Workbench, snap: &Snapshot, d: Draft, r: &Reference, test_first: bool) {
    let instance = instance_of(snap, &d, r);
    // the digest of the entry the flow started from
    let based_on = d.start.as_ref().map(seal::instance_digest);
    // replacing keys (or adding over an instance that has some) keeps the old ones as previous
    let keep_previous = d.mode != Mode::Add || has_keys(snap, r);
    // Replace Keys shows no field of the instance: it sends the keys only, and the service
    // takes every other field from the sealed copy
    let keys_only = d.mode != Mode::Add && d.start.is_some();
    let Draft { mode, template, project, label, environment, secrets, plain, vars, start, .. } = d;
    // what Edit starts again from: names and plain values, no secret
    let again = Draft { mode, template, project, label, environment, secrets: Vec::new(), plain, plain_asked: 0, vars, vars_asked: 0, start, loaded: true };
    let reference = r.clone();
    let command = move |instance: &Instance, based_on: &Option<String>, secrets: &Vec<(String, SecretValue)>, seen, test_first| {
        if keys_only {
            Command::SetKeys { reference: reference.clone(), secrets: secrets.clone(), keep_previous, seen, test_first }
        } else {
            Command::SaveInstance { instance: instance.clone(), based_on: based_on.clone(), secrets: secrets.clone(), keep_previous, seen, test_first }
        }
    };
    // A template (or this instance's settings) the sealed copy does not hold yet is shown
    // first: the review step, then the same values sent again with its digest. The values
    // wait here, in this closure, until the review is answered (wiped when it is dropped).
    let template = instance.template.clone();
    if !test_first {
        let make = move |_: &mut Workbench, seen| command(&instance, &based_on, &secrets, seen, test_first);
        super::actions::send_reviewed(wb, super::actions::Reviewed::new(&template, make, shown));
        return;
    }
    // The keys wait in the service while the test runs: turning Vault off now would lose them.
    // Each send counts once; each answer (a review's too) uncounts it.
    let make = move |wb: &mut Workbench, seen| {
        super::st(wb).save_tests += 1;
        command(&instance, &based_on, &secrets, seen, test_first)
    };
    let sent = super::actions::send_reviewed(wb, super::actions::Reviewed::new(&template, make, move |wb, _cx, r| {
        match r {
            Ok(Outcome::TestFailed { pending, test }) => test_failed(wb, pending, &test, again),
            Ok(_) => {}
            Err(f) => flow_fail(wb, &f),
        }
    }).on_answer(|wb| {
        let c = super::st(wb);
        c.save_tests = c.save_tests.saturating_sub(1);
    }));
    if sent == 0 {
        // refused (Vault is off): no callback will come
        super::st(wb).save_tests = 0;
    }
}

/// What a failed test says: its status, else its error.
fn failure_text(t: &LastTest) -> String {
    match (t.status, &t.error) {
        (Some(s), _) => s.to_string(),
        (None, Some(e)) => e.clone(),
        (None, None) => "failed".into(),
    }
}

/// Save and Test failed: the values wait in the service under `pending`. Save Anyway writes
/// them; Edit wipes them and asks again (project and environment kept); Cancel (the
/// default, and Escape) wipes them.
fn test_failed(wb: &mut Workbench, pending: u64, test: &LastTest, again: Draft) {
    let m = Modal::new(&format!("The test failed: {}", failure_text(test)), NOTHING_SAVED, &["Save Anyway", "Edit", "Cancel"], 2, move |wb, _cx, c| {
        send(wb, Command::ResolvePending { pending, save: c == 0 }, shown);
        if c == 1 {
            step(wb, again);
        }
    })
    .safe(1);
    super::show_modal(wb, m);
}

// --- Edit -----------------------------------------------------------------------------------

/// Edit the instance `key` (a reference): its label, base URL and variables; the keys stay.
/// An environment without an instance yet is added instead.
pub fn edit(wb: &mut Workbench, cx: &mut Cx, key: &str) {
    let Ok(r) = Reference::parse(key) else { return };
    let Some(snap) = st(wb).snap.clone() else {
        super::ensure_started(wb);
        return;
    };
    match snap.connections.instance(&r).cloned() {
        // the digest of the entry the form opens on
        Some(i) => edit_pick(wb, seal::instance_digest(&i), i),
        None => with_vault(wb, cx, move |wb, _cx| step(wb, Draft::at(Mode::Add, &r))),
    }
}

/// The edit pick: "Label", "Base URL for this instance", each variable, "Done" (saves).
fn edit_pick(wb: &mut Workbench, based_on: String, inst: Instance) {
    let Some(snap) = st(wb).snap.clone() else { return };
    let Some(t) = snap.connections.template(&inst.template).cloned() else { return };
    let not_set = || "not set".to_string();
    let mut items = vec![
        QuickItem { label: "Label".into(), description: inst.label.clone().unwrap_or_else(not_set), id: "label".into(), ..QuickItem::default() },
        QuickItem {
            label: "Base URL for this instance".into(),
            description: inst.base_url.clone().unwrap_or_else(|| "the template's".into()),
            id: "base_url".into(),
            ..QuickItem::default()
        },
    ];
    for v in &t.vars {
        let description = inst.vars.get(v).map(|x| format!("{x} (not secret)")).unwrap_or_else(not_set);
        items.push(QuickItem { label: v.clone(), description, id: format!("var:{v}"), ..QuickItem::default() });
    }
    items.push(item(DONE, DONE));
    let title = format!("Edit {}", inst.reference());
    super::pick(wb, &title, items, move |wb, _cx, it| {
        let mut inst = inst;
        let initial = |s: &Option<String>| s.clone().unwrap_or_default();
        let range = |s: &str| Some(0..s.chars().count());
        match it.id.as_str() {
            "label" => {
                let init = initial(&inst.label);
                super::prompt(wb, "Label", &init, range(&init), move |wb, _cx, text| {
                    inst.label = Some(text.trim().to_string()).filter(|s| !s.is_empty());
                    edit_pick(wb, based_on, inst);
                });
            }
            "base_url" => {
                let init = initial(&inst.base_url);
                super::prompt(wb, "Base URL for this instance (empty: the template's)", &init, range(&init), move |wb, _cx, text| {
                    let text = text.trim();
                    if !text.is_empty()
                        && let Err(e) = t.check_instance_base_url(text)
                    {
                        wb.notify(Level::Error, &sentence(&e.0));
                    } else {
                        let url = Some(text.to_string()).filter(|s| !s.is_empty());
                        if url != inst.base_url {
                            // the last test was of the other URL
                            inst.last_test = None;
                        }
                        inst.base_url = url;
                    }
                    edit_pick(wb, based_on, inst);
                });
            }
            DONE => {
                let unchanged = st(wb).snap.as_deref().and_then(|s| s.connections.instance(&inst.reference())) == Some(&inst);
                if !unchanged {
                    let t = inst.template.clone();
                    let make = move |_: &mut Workbench, seen| Command::SaveInstance { instance: inst.clone(), based_on: Some(based_on.clone()), secrets: Vec::new(), keep_previous: false, seen, test_first: false };
                    super::actions::send_reviewed(wb, super::actions::Reviewed::new(&t, make, shown));
                }
            }
            id => {
                let Some(v) = id.strip_prefix("var:").map(str::to_string) else { return };
                let init = inst.vars.get(&v).cloned().unwrap_or_default();
                super::prompt(wb, &var_message(&v), &init, range(&init), move |wb, _cx, text| {
                    set_var(&mut inst.vars, v, &text);
                    edit_pick(wb, based_on, inst);
                });
            }
        }
    });
}

// --- Replace Keys, previous keys ------------------------------------------------------------

/// `vault.replaceKeys {"key"}`: an environment's keys; a project's environments one
/// after another; a template's through an import.
fn replace_keys(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let Some(key) = key_arg(wb, a) else { return };
    if let Some(t) = key.strip_prefix("t:") {
        super::import::start(wb, cx, Some(t));
        return;
    }
    with_vault(wb, cx, move |wb, _cx| {
        let Some(snap) = st(wb).snap.clone() else { return };
        if let Some(r) = key.strip_prefix("i:").and_then(|r| Reference::parse(r).ok()) {
            step(wb, Draft::at(Mode::Replace, &r));
        } else if let Some((t, p)) = key.strip_prefix("p:").and_then(|k| k.split_once('/')) {
            replace_in_project(wb, &snap, t, p);
        }
    });
}

/// The environments of project `p` of template `t`; each chosen one asks for its keys, then
/// the pick comes back until "Done".
fn replace_in_project(wb: &mut Workbench, snap: &Snapshot, t: &str, p: &str) {
    let Some(template) = snap.connections.template(t) else { return };
    let (name, project) = (t.to_string(), p.to_string());
    let placeholder = format!("Replace the keys of {t}/{p}");
    pick_environment(wb, snap, template, Some(p), &placeholder, true, move |wb, env| {
        let Ok(r) = Reference::new(&name, Some(&project), env) else { return };
        step(wb, Draft::at(Mode::ReplaceInProject, &r));
    });
}

/// The scope of a row key for `RestorePrevious` / `ForgetPrevious`.
fn scope(key: &str) -> Option<(String, Option<String>, Option<String>)> {
    if let Some(t) = key.strip_prefix("t:") {
        return Some((t.to_string(), None, None));
    }
    if let Some((t, p)) = key.strip_prefix("p:").and_then(|k| k.split_once('/')) {
        return Some((t.to_string(), Some(p.to_string()), None));
    }
    let r = key.strip_prefix("i:").and_then(|r| Reference::parse(r).ok())?;
    Some((r.template, r.project, Some(r.environment)))
}

/// The instances under `key` that have previous keys.
fn with_previous(snap: &Snapshot, key: &str) -> usize {
    super::actions::refs_of(snap, key).iter().filter(|r| snap.previous.contains(&r.to_string())).count()
}

/// The note of a Restore or Forget from the service's answer. `Restored(k)`: `k` fields came
/// back; the instances they belong to are counted in the snapshot that came with the answer
/// (a restored key's replaced value is its previous now). Forget answers only that it was done.
fn previous_note(snap: Option<&Snapshot>, key: &str, outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Restored(0) => Some("There are no previous keys to restore.".into()),
        Outcome::Restored(_) => Some(format!("Restored the previous keys of {}.", instances(snap.map_or(0, |s| with_previous(s, key)).max(1)))),
        Outcome::Done => Some("Forgot the previous keys.".into()),
        _ => None,
    }
}

fn instances(n: usize) -> String {
    if n == 1 { "1 instance".into() } else { format!("{n} instances") }
}

/// `vault.restorePrevious` (`restore`) and `vault.forgetPrevious`: through the
/// vault; the note under the row says how it went.
fn previous(wb: &mut Workbench, cx: &mut Cx, a: &Value, restore: bool) {
    let Some(key) = key_arg(wb, a) else { return };
    let Some((template, project, environment)) = scope(&key) else { return };
    with_vault(wb, cx, move |wb, _cx| {
        let c = if restore { Command::RestorePrevious { template, project, environment } } else { Command::ForgetPrevious { template, project, environment } };
        send(wb, c, move |wb, cx, r| match r {
            Ok(o) => {
                if let Some(text) = previous_note(st(wb).snap.as_deref(), &key, &o) {
                    set_note(wb, cx, &key, &text);
                }
            }
            Err(f) => fail(wb, &f),
        });
    });
}

/// A note under the row `key` for a few seconds (the view's notes; their end is one wake).
/// The row is selected, so the note shows whatever started the action (menu, inline
/// action, palette).
fn set_note(wb: &mut Workbench, cx: &mut Cx, key: &str, text: &str) {
    st(wb).tree.select_request = Some(key.to_string());
    progress::note(wb, &format!("{NOTE_PREFIX}{key}"), text);
    progress::kick(wb, cx);
}

/// The note under the row `key`, while it lasts.
pub fn note(wb: &Workbench, key: &str) -> Option<String> {
    let (text, _, until) = wb.agent.custom.progress.notes.get(&format!("{NOTE_PREFIX}{key}"))?;
    until.is_none_or(|u| u > std::time::Instant::now()).then(|| text.clone())
}

/// Register this part's commands: Add Instance (palette), and the row actions.
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    wb.commands.register(Cmd::new("vault.addInstance", "Add Connection Instance...", add).category("Vault"));
    wb.commands.register(Cmd::new("vault.replaceKeys", "Replace Connection Keys...", replace_keys).hidden());
    wb.commands.register(Cmd::new("vault.restorePrevious", "Restore Previous Connection Keys", |wb, cx, a| previous(wb, cx, a, true)).hidden());
    wb.commands.register(Cmd::new("vault.forgetPrevious", "Forget Previous Connection Keys", |wb, cx, a| previous(wb, cx, a, false)).hidden());
}

/// This part's dump-state: nothing (a flow's state is its Quick Input's, and holds values).
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}

//! The call log: the selected environment row's last lines, Show Log (a read-only virtual
//! tab), Clear Log; dumped as `/vault/log`.
//!
//! Every read goes through the service thread (`Command::ReadLog`); nothing here touches a
//! file, runs a timer or tails: a tab shows the log as it was when Show Log last ran. The
//! lines are `log::format_line` of the entries, as the engine wrote them (already masked).

use super::{send, st};
use crate::docs::DocId;
use crate::modal::Modal;
use crate::notify::Level;
use crate::quick_input::QuickItem;
use crate::workbench::{OpenOptions, Workbench};
use ferrum_vault::model::Reference;
use ferrum_vault::service::{Command, Outcome};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// How many lines sit under the selected environment row.
const TAIL_LINES: usize = 5;
/// How many lines a log tab holds at most.
const TAB_LINES: usize = 5000;

/// The log UI's state.
#[derive(Default)]
pub struct LogUi {
    /// The selected environment row's last lines: (its key, the lines).
    tail: Option<(String, Vec<String>)>,
    /// Which selection the last `ReadLog` for the tail was for (a late answer is dropped).
    asked: u64,
    /// The log tabs opened in this window, by document key.
    tabs: BTreeMap<String, DocId>,
}

/// The last log lines of the row `key` (shown under the selected row); empty for any row
/// but an environment, and until the first answer.
pub fn tail(wb: &Workbench, key: &str) -> Vec<String> {
    match &wb.agent.custom.vault.log.tail {
        Some((k, lines)) if k == key => lines.clone(),
        _ => Vec::new(),
    }
}

/// The selected row changed (None: nothing selected), or a test run ended: ask for the last
/// lines of an environment row.
pub fn selection_changed(wb: &mut Workbench, key: Option<&str>) {
    if super::unlock::guest(wb) {
        return;
    }
    let log = &mut st(wb).log;
    log.asked += 1;
    let asked = log.asked;
    let Some(key) = key else {
        log.tail = None;
        return;
    };
    let Some(Scope { template, project, environment: Some(environment) }) = Scope::of(key) else {
        log.tail = None;
        return;
    };
    if log.tail.as_ref().is_some_and(|(k, _)| k != key) {
        log.tail = None;
    }
    let key = key.to_string();
    send(wb, Command::ReadLog { template, project, environment: Some(environment), last: TAIL_LINES }, move |wb, _cx, r| {
        let log = &mut st(wb).log;
        if log.asked == asked
            && let Ok(Outcome::Log(lines)) = r
        {
            log.tail = Some((key, lines));
        }
    });
}

/// What a row key covers: a template, a project, or one environment.
struct Scope {
    template: String,
    project: Option<String>,
    environment: Option<String>,
}

impl Scope {
    fn of(key: &str) -> Option<Scope> {
        if let Some(t) = key.strip_prefix("t:") {
            return Some(Scope { template: t.to_string(), project: None, environment: None });
        }
        if let Some(rest) = key.strip_prefix("p:") {
            let (template, project) = rest.split_once('/')?;
            return Some(Scope { template: template.to_string(), project: Some(project.to_string()), environment: None });
        }
        let r = Reference::parse(key.strip_prefix("i:")?).ok()?;
        Some(Scope { template: r.template, project: r.project, environment: Some(r.environment) })
    }

    /// `catalogs/catalog/stage`.
    fn path(&self) -> String {
        let mut s = self.template.clone();
        for part in [&self.project, &self.environment].into_iter().flatten() {
            s.push('/');
            s.push_str(part);
        }
        s
    }
}

const DOC_PREFIX: &str = "vault-log:";

fn show(wb: &mut Workbench, scope: Scope) {
    let path = scope.path();
    let Scope { template, project, environment } = scope;
    send(wb, Command::ReadLog { template, project, environment, last: TAB_LINES }, move |wb, cx, r| match r {
        Ok(Outcome::Log(lines)) => {
            let key = format!("{DOC_PREFIX}{path}");
            let doc = wb.docs.open_virtual(&key, &format!("Vault log: {path}"), "Read-only: the vault's call log");
            fill(wb, doc, &lines);
            st(wb).log.tabs.insert(key, doc);
            let last = lines.len().max(1) as u32;
            wb.open_doc(cx, doc, OpenOptions { preview: false, focus: true, goto: Some((last, 1)), ..Default::default() });
        }
        Ok(_) => {}
        Err(f) => super::fail(wb, &f),
    });
}

/// Put `lines` (newest last, no trailing newline) in a log tab.
fn fill(wb: &mut Workbench, doc: DocId, lines: &[String]) {
    if wb.replace_text(doc, &ferrum_text::Rope::from(lines.join("\n").as_str()), crate::docs::bus::EditOrigin::Virtual).is_err() {
        ::log::warn!("vault: the log tab could not be filled");
    }
    wb.docs.mark_clean(doc);
}

/// The row key of the arguments, else the selected row.
fn key_arg(wb: &Workbench, a: &Value) -> Option<String> {
    a.get("key").and_then(Value::as_str).map(str::to_string).or_else(|| wb.agent.custom.vault.tree.selected.clone())
}

fn pick_template(wb: &mut Workbench, title: &str, then: impl Fn(&mut Workbench, String) + 'static) {
    let Some(snap) = st(wb).snap.clone() else {
        super::ensure_started(wb);
        return;
    };
    let mut items: Vec<QuickItem> = snap.connections.templates.iter().map(|t| QuickItem { label: t.name.clone(), id: t.name.clone(), ..QuickItem::default() }).collect();
    if items.is_empty() {
        wb.notify(Level::Info, "There are no templates yet.");
        return;
    }
    // what concerns no single key
    let terminals = ferrum_vault::log::TERMINALS;
    items.push(QuickItem { label: "Vault terminals".into(), id: terminals.into(), ..QuickItem::default() });
    super::pick(wb, title, items, move |wb, _cx, item| then(wb, item.id.clone()));
}

fn show_log(wb: &mut Workbench, a: &Value) {
    if let Some(scope) = key_arg(wb, a).and_then(|k| Scope::of(&k)) {
        show(wb, scope);
        return;
    }
    pick_template(wb, "Show the log of", |wb, t| show(wb, Scope { template: t, project: None, environment: None }));
}

fn clear_log(wb: &mut Workbench, a: &Value) {
    let confirmed = super::pre_confirmed(wb, a);
    let named = a.get("template").and_then(Value::as_str).map(str::to_string).or_else(|| key_arg(wb, a).and_then(|k| Scope::of(&k)).map(|s| s.template));
    match named {
        Some(t) => ask_clear(wb, t, confirmed),
        None => pick_template(wb, "Clear the log of", move |wb, t| ask_clear(wb, t, confirmed)),
    }
}

fn ask_clear(wb: &mut Workbench, template: String, confirmed: bool) {
    if confirmed {
        clear(wb, template);
        return;
    }
    let m = Modal::new(&format!("Clear the log of {template}?"), "Its calls are removed from the log file and from every open log tab. This cannot be undone.", &["Clear Log", "Cancel"], 1, move |wb, _cx, c| {
        if c == 0 {
            clear(wb, template.clone());
        }
    });
    super::show_modal(wb, m);
}

fn clear(wb: &mut Workbench, template: String) {
    let t = template.clone();
    send(wb, Command::ClearLog { template }, move |wb, _cx, r| {
        if let Err(f) = r {
            super::fail(wb, &f);
            return;
        }
        let tabs: Vec<DocId> = st(wb).log.tabs.iter().filter(|(k, _)| of_template(k, &t)).map(|(_, d)| *d).collect();
        for doc in tabs {
            if wb.docs.get(doc).is_some() {
                fill(wb, doc, &[]);
            }
        }
        let log = &mut st(wb).log;
        if let Some((k, _)) = &log.tail
            && Scope::of(k).is_some_and(|s| s.template == t)
        {
            log.tail = None;
        }
    });
}

/// Is the document key `vault-log:<path>` one of template `t`'s?
fn of_template(doc_key: &str, t: &str) -> bool {
    doc_key.strip_prefix(DOC_PREFIX).is_some_and(|p| p.split('/').next() == Some(t))
}

/// Register this part's commands.
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    wb.commands.register(Cmd::new("vault.showLog", "Show Log", |wb, _cx, a| show_log(wb, a)).category("Vault"));
    wb.commands.register(Cmd::new("vault.clearLog", "Clear Log", |wb, _cx, a| clear_log(wb, a)).category("Vault"));
}

/// This part's dump-state: the open log tabs and the tail under the selected row.
pub fn dump(wb: &Workbench) -> Value {
    let log = &wb.agent.custom.vault.log;
    let mut tabs: Vec<String> = log.tabs.values().filter_map(|d| wb.docs.get(*d)).filter_map(|d| d.virtual_name.clone()).collect();
    tabs.sort();
    let tail = log.tail.as_ref().map(|(k, l)| json!({"key": k, "lines": l.len()}));
    json!({"tabs": tabs, "tail": tail})
}

//! What the user is told about a grammar group: the
//! prompt to install a group that is not installed, and the notice for one that could not be
//! loaded. Built only without `bundled-grammars` in effect; with the grammars in the binary
//! nothing here ever shows.
//!
//! Decided where the document's language is known: when a file document is shown in an editor
//! ([`document_shown`]: the load of a document with a tab, or a tab given to a loaded document),
//! never inside the grammar source and never per keystroke. Only the document's own language
//! counts: an injected block (a Markdown fence) of a missing group is plain text and asks nothing.
//! The loader's answer may not be known yet (the syntax worker is loading): the group then waits,
//! and the answer is read on a later wake ([`decide`]); nothing is polled and no timer is armed.
//!
//! When the group is
//! - `missing` with an entry for this platform (not installed): "Syntax highlighting for <language>
//!   is not installed (<n.n> MB)." [Install] [Not Now] [Don't Ask Again], once per group per
//!   session, never again after "Don't Ask Again" (`dont_show` key `components.grammars.<group>`);
//! - `missing` with no entry (a development build) or another platform's: nothing;
//! - `refused` (damaged, unreadable, writable by others, a link, no `/proc`): what is wrong and
//!   where it is fixed (the Extensions view), once per group per session, whatever "Don't Ask
//!   Again" says (that declines the offer, not reports of a broken install); no download is offered;
//! - failed with an error that may pass, or not tried yet: nothing yet (it is decided when the
//!   answer comes); `loaded`: nothing.
//!
//! When the group arrives another way (installed from the Extensions view, or loaded), its prompt or
//! notice goes (`components::grammars_arrived`).

use super::grammars;
use crate::docs::DocId;
use crate::notify::{Level, ToastAction};
use crate::workbench::Workbench;
use ferrum_syntax::GrammarGroup;
use serde_json::{Value, json};

/// The group's short name: `web`, `systems`, `scripting`, `data`.
fn short(g: GrammarGroup) -> &'static str {
    g.id().strip_prefix("grammars-").unwrap_or(g.id())
}

/// The `dont_show` key of "Don't Ask Again" for `g`, which is also the toast's key.
pub fn key(g: GrammarGroup) -> String {
    format!("components.grammars.{}", short(g))
}

fn dont_show(wb: &Workbench, g: GrammarGroup) -> bool {
    wb.store.state.dont_show.contains(&key(g))
}

/// What this window decided and is waiting for (session only).
#[derive(Default)]
pub struct Prompts {
    /// Groups already asked about (or explained) this session.
    asked: Vec<GrammarGroup>,
    /// Groups whose loader answer is not known yet, with the language name to show.
    waiting: Vec<(GrammarGroup, &'static str)>,
    /// How many install prompts were shown per group (`/components/grammarPrompts`).
    shown: Vec<(GrammarGroup, u32)>,
}

/// A file document is shown in an editor (loaded with a tab, or a tab given to a loaded document).
pub fn document_shown(wb: &mut Workbench, doc: DocId) {
    if cfg!(feature = "bundled-grammars") {
        return;
    }
    let Some(d) = wb.docs.get(doc) else { return };
    // A document with no tab (an agent's background read) asks nothing; neither does one that
    // is never highlighted (too large, syntax off) or that is not a file.
    if d.views == 0 || !d.is_ready() || d.large || d.host_path().is_none() || !wb.docs.syntax_enabled() {
        return;
    }
    let lang = d.language;
    let Some(g) = lang.group() else { return };
    let p = &wb.components.prompts;
    if p.asked.contains(&g) || p.waiting.iter().any(|(x, _)| *x == g) || grammars::state_name(g) == "loaded" {
        return;
    }
    wb.components.prompts.waiting.push((g, lang.name));
    decide(wb);
}

/// Read the loader's answer for the groups that wait; returns whether something was shown. Cheap
/// when nothing waits (called on every wake).
pub fn decide(wb: &mut Workbench) -> bool {
    // Nothing to do (also while a group waits for its answer): no allocation on a wake.
    if wb.components.prompts.waiting.iter().all(|(g, _)| grammars::state_name(*g) == "untried") {
        return false;
    }
    let mut shown = false;
    let waiting = std::mem::take(&mut wb.components.prompts.waiting);
    for (g, name) in waiting {
        match grammars::state_name(g) {
            "loaded" => {}
            "missing" => shown |= ask(wb, g, name),
            "refused" => shown |= explain(wb, g, name),
            // Not tried yet, or failed with an error that may pass: still waiting.
            _ => wb.components.prompts.waiting.push((g, name)),
        }
    }
    shown
}

/// The group is not installed: offer it, when installing can help and this window can do it.
fn ask(wb: &mut Workbench, g: GrammarGroup, name: &str) -> bool {
    wb.components.prompts.asked.push(g);
    let id = g.id();
    // No entry (a development build) or another platform's file: installing cannot help.
    if dont_show(wb, g) || !grammars::installable(g) || super::store().is_none() || super::is_downloading(wb, id) {
        return false;
    }
    let size = super::entry(id).map_or(0, |e| e.size);
    let text = format!("Syntax highlighting for {name} is not installed ({}).", super::megabytes(size));
    let args = json!({ "group": id });
    let actions = vec![
        ToastAction::new("Install", "ferrum.components.install", json!({ "id": id, "then": "reloadGrammars" })),
        ToastAction::new("Not Now", "ferrum.components.grammarsNotNow", args.clone()),
        ToastAction::new("Don't Ask Again", "ferrum.components.grammarsDontAsk", args),
    ];
    wb.toasts.push_keyed(&key(g), Level::Info, &text, actions, true);
    match wb.components.prompts.shown.iter_mut().find(|(x, _)| *x == g) {
        Some((_, n)) => *n += 1,
        None => wb.components.prompts.shown.push((g, 1)),
    }
    true
}

/// The group's file is there and was refused: say what is wrong and where it is fixed. No
/// download is offered (the Extensions view's row has the actions).
fn explain(wb: &mut Workbench, g: GrammarGroup, name: &str) -> bool {
    wb.components.prompts.asked.push(g);
    let why = grammars::reason(g).unwrap_or_default();
    let why = why.trim_end_matches('.');
    let text = if why.is_empty() {
        format!("Syntax highlighting for {name} could not be loaded. See \"{}\" in the Extensions view.", super::title(g.id()))
    } else {
        format!("Syntax highlighting for {name} could not be loaded: {why}. See \"{}\" in the Extensions view.", super::title(g.id()))
    };
    wb.toasts.push_keyed(&key(g), Level::Warning, &text, vec![ToastAction::new("Show Extensions", "workbench.view.extensions", Value::Null)], false);
    true
}

fn group_arg(a: &Value) -> Option<GrammarGroup> {
    a.get("group").and_then(Value::as_str).and_then(grammars::group_of)
}

/// The prompt's "Not Now": nothing more this session (the group is already marked asked).
pub fn not_now(wb: &mut Workbench, a: &Value) {
    if let Some(g) = group_arg(a) {
        wb.toasts.dismiss_key(&key(g));
    }
}

/// The prompt's "Don't Ask Again", remembered in the state store.
pub fn dont_ask(wb: &mut Workbench, a: &Value) {
    let Some(g) = group_arg(a) else { return };
    wb.toasts.dismiss_key(&key(g));
    if !dont_show(wb, g) {
        wb.store.state.dont_show.push(key(g));
        wb.store.save_in_background();
    }
}

/// `/components/grammarPrompts`: install prompts shown per group this session.
pub fn dump(wb: &Workbench) -> Value {
    let p = &wb.components.prompts;
    Value::Object(grammars::GROUPS.iter().map(|g| (g.id().to_string(), json!(p.shown.iter().find(|(x, _)| x == g).map_or(0, |(_, n)| *n)))).collect())
}

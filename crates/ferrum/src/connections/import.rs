//! Import Keys: the source (a file, or the clipboard), the format and the column mapping,
//! and the masked preview; dumped as `/connections/import`.
//!
//! * The file is read once, by the service (`ImportParse`): it is never opened as a
//!   document, never added to recent files, never in the session or the journal. Its path
//!   stays in memory (`last_path`) and nowhere else. The file dialog is always the local
//!   one, also in a remote window: keys never go to a remote host.
//! * The service keeps the bytes and the values under the import's id; this side keeps only
//!   the preview (names, statuses and lengths). Every way out of the flow (Cancel, Escape,
//!   Close, a step cancelled with Escape, a new import) sends `ImportDiscard` once: the
//!   preview is taken when it is sent.

use super::unlock::with_vault;
use super::{fail, send, st};
use crate::modal::{DetailRow, Modal, Summary, Tone};
use crate::notify::Level;
use crate::quick_input::{self, QuickItem};
use crate::workbench::Workbench;
use ferrum_connections::import::{Column, Format, Mapping, PreviewRow, Source, Status};
use ferrum_connections::model::Template;
use ferrum_connections::service::{Command, FailureCode, ImportPreview, ImportSource, Outcome};
use ferrum_gfx::Cx;
use serde_json::{Value, json};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

const CHOOSE_FILE: &str = "Choose File...";
const PASTE: &str = "Paste from Clipboard";
const CONTINUE: &str = "Continue";
const CHANGE_FORMAT: &str = "Change format...";
const CHANGE_MAPPING: &str = "Change column mapping...";
const TITLE_ITEM: &str = "Title to split with a pattern...";
/// The preview's check row (offered when the template has a test request).
pub const TEST_FIRST: &str = "Test new keys first and import only the ones that pass";
const FROM_FILE: &str = "Ferrum reads the file once and does not keep it.";
const FROM_CLIPBOARD: &str = "Ferrum reads the clipboard once and does not keep it.";

/// The import UI's state. Holds no value: the preview has names and lengths only.
#[derive(Default)]
pub struct ImportUi {
    pub stage: Stage,
    /// The template the import goes into.
    pub template: String,
    /// The open import's preview (the service keeps its values under `preview.import`).
    pub preview: Option<ImportPreview>,
    /// The preview's "Test new keys first" check row.
    pub test_first: Rc<Cell<bool>>,
    /// The file of the last import (memory only: never written anywhere).
    pub last_path: Option<PathBuf>,
    /// Counts the flows and parses started: an answer to an older one is discarded.
    generation: u64,
}

/// Where the flow is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stage {
    /// No import open (choosing a template or a source).
    #[default]
    Source,
    /// `ImportParse` sent.
    Parsing,
    /// The format and mapping steps (the detected pick, a column pick, the pattern prompt).
    Mapping,
    /// The preview modal.
    Preview,
    Testing,
    Applying,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Stage::Source => "source",
            Stage::Parsing => "parsing",
            Stage::Mapping => "mapping",
            Stage::Preview => "preview",
            Stage::Testing => "testing",
            Stage::Applying => "applying",
        }
    }
}

/// Where the keys come from.
enum Src {
    /// Ask: "Choose File..." or "Paste from Clipboard".
    Ask,
    File(PathBuf),
    Clipboard,
}

fn ui(wb: &mut Workbench) -> &mut ImportUi {
    &mut st(wb).import
}

fn item(label: &str, id: &str) -> QuickItem {
    QuickItem { label: label.to_string(), id: id.to_string(), ..QuickItem::default() }
}

/// A step of the open import: a pick whose question is `message`. Escape discards the import.
fn step_pick(wb: &mut Workbench, message: &str, items: Vec<QuickItem>, on_pick: impl FnOnce(&mut Workbench, &mut Cx, &QuickItem) + 'static) {
    quick_input::open_pick(wb, "", items, on_pick);
    escape_discards(wb, message);
}

/// A step of the open import: a prompt. Escape discards the import.
fn step_prompt(wb: &mut Workbench, message: &str, initial: &str, on_accept: impl FnOnce(&mut Workbench, &mut Cx, String) + 'static) {
    quick_input::open_prompt(wb, message, initial, Some(0..initial.len()), on_accept);
    escape_discards(wb, message);
}

fn escape_discards(wb: &mut Workbench, message: &str) {
    if let Some(q) = wb.quick.as_mut() {
        q.message = message.to_string();
        q.hooks.on_cancel = Some(Rc::new(discard));
    }
}

/// Drop the open import: the service wipes its values. Sent at most once per import (the
/// preview is taken).
pub fn discard(wb: &mut Workbench) {
    let u = ui(wb);
    u.stage = Stage::Source;
    let Some(p) = u.preview.take() else { return };
    send(wb, Command::ImportDiscard { import: p.import }, |wb, _cx, r| {
        if let Err(f) = r {
            fail(wb, &f);
        }
    });
}

/// The template of a row key (`t:`, `p:`, `i:`).
fn template_of_key(key: &str) -> Option<String> {
    let rest = key.strip_prefix("t:").or_else(|| key.strip_prefix("p:")).or_else(|| key.strip_prefix("i:"))?;
    rest.split('/').next().filter(|t| !t.is_empty()).map(str::to_string)
}

/// Start an import (into this template, or ask which).
pub fn start(wb: &mut Workbench, cx: &mut Cx, template: Option<&str>) {
    begin(wb, cx, template.map(str::to_string), Src::Ask);
}

/// `connections.importKeys {"key"?, "template"?, "path"?, "source"?: "clipboard"}`.
fn import_keys(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let arg = |k: &str| a.get(k).and_then(Value::as_str);
    let template = arg("template").map(str::to_string).or_else(|| arg("key").and_then(template_of_key));
    let from = match (arg("path"), arg("source")) {
        (Some(p), _) => Src::File(PathBuf::from(p)),
        (None, Some("clipboard")) => Src::Clipboard,
        _ => Src::Ask,
    };
    begin(wb, cx, template, from);
}

/// The template (a pick when none is given), then the vault, then the source.
fn begin(wb: &mut Workbench, cx: &mut Cx, template: Option<String>, from: Src) {
    // a flow left open (another quick input replaced its step) ends here
    discard(wb);
    ui(wb).generation += 1;
    let Some(snap) = st(wb).snap.clone() else {
        // first use: once the model is here
        send(wb, Command::Load, move |wb, cx, r| {
            st(wb).loaded = true;
            match r {
                Ok(_) if st(wb).snap.is_some() => begin(wb, cx, template, from),
                Ok(_) => {}
                Err(f) => fail(wb, &f),
            }
        });
        return;
    };
    match template {
        Some(t) if snap.connections.template(&t).is_some() => with_vault(wb, cx, move |wb, cx| source(wb, cx, t, from)),
        Some(t) => wb.notify(Level::Error, &format!("The template '{t}' no longer exists.")),
        None => {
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
            quick_input::open_pick(wb, "Import keys into", items, move |wb, cx, it| {
                let t = it.id.clone();
                with_vault(wb, cx, move |wb, cx| source(wb, cx, t, from));
            });
        }
    }
}

/// The source step (the vault is usable).
fn source(wb: &mut Workbench, cx: &mut Cx, template: String, from: Src) {
    let u = ui(wb);
    u.template = template;
    u.stage = Stage::Source;
    match from {
        // the service checks and reads it (no file IO here; its answers name no path)
        Src::File(p) => file_chosen(wb, cx, p),
        Src::Clipboard => paste(wb, cx),
        Src::Ask => {
            let items = vec![item(CHOOSE_FILE, "file"), item(PASTE, "clipboard")];
            quick_input::open_pick(wb, "Import keys from", items, |wb, cx, it| match it.id.as_str() {
                // the local system dialog, also in a remote window (`Purpose::ImportKeys`)
                "file" => crate::dialogs::import_keys(wb, cx),
                _ => paste(wb, cx),
            });
        }
    }
}

/// The file the dialog (or the command) chose: the service reads it once.
pub fn file_chosen(wb: &mut Workbench, cx: &mut Cx, path: PathBuf) {
    if ui(wb).template.is_empty() {
        return;
    }
    with_vault(wb, cx, move |wb, _cx| parse(wb, ImportSource::File(path.clone()), Some(path)));
}

/// The clipboard's text as the source (moved into the command, wiped by the service).
fn paste(wb: &mut Workbench, cx: &mut Cx) {
    let Some(text) = cx.clipboard_get().filter(|t| !t.trim().is_empty()) else {
        wb.notify(Level::Info, "The clipboard has no text.");
        return;
    };
    parse(wb, ImportSource::Bytes(Source::from_bytes(text.into_bytes())), None);
}

fn parse(wb: &mut Workbench, source: ImportSource, path: Option<PathBuf>) {
    let u = ui(wb);
    u.stage = Stage::Parsing;
    u.last_path = path;
    u.generation += 1;
    let generation = u.generation;
    let template = u.template.clone();
    send(wb, Command::ImportParse { template, source, format: None, mapping: None, env_pattern: None }, move |wb, _cx, r| {
        let current = ui(wb).generation == generation;
        match r {
            Ok(Outcome::Preview(p)) if current => got_preview(wb, *p, true),
            // an older flow's: nobody shows it
            Ok(Outcome::Preview(p)) => {
                send(wb, Command::ImportDiscard { import: p.import }, |_, _, _| {});
            }
            Ok(_) => {}
            Err(f) if current => {
                ui(wb).stage = Stage::Source;
                fail(wb, &f);
            }
            Err(_) => {}
        }
    });
}

/// A new preview. `fresh` (just parsed, or another format): the mapping step opens by itself
/// when a needed column has none; a `.env` file asks for its name pattern.
fn got_preview(wb: &mut Workbench, p: ImportPreview, fresh: bool) {
    let u = ui(wb);
    u.stage = Stage::Mapping;
    let format = p.format;
    let unmatched = unmatched(&p);
    // a secret field, the project or the environment has no column (the service says which)
    let needs = !p.missing.is_empty();
    u.preview = Some(p);
    if fresh {
        match format {
            Format::Env => return env_pattern(wb),
            _ if needs && !unmatched.is_empty() => return ask_columns(wb, unmatched),
            _ => {}
        }
    }
    detected(wb);
}

/// The columns mapped to nothing.
fn unmatched(p: &ImportPreview) -> Vec<usize> {
    let Some(m) = &p.mapping else { return Vec::new() };
    m.columns.iter().enumerate().filter(|(_, c)| **c == Column::Ignore).map(|(i, _)| i).collect()
}

/// Can a header be shown? A name of at most 40 letters, digits, spaces, `_`, `.` and `-`,
/// with at most two digits. Anything else (a header row the service did not catch as data,
/// a key-like cell) is shown by its number only.
fn header_is_name(h: &str) -> bool {
    let ok_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '.' | '-');
    !h.trim().is_empty() && h.chars().count() <= 40 && h.chars().all(ok_char) && h.chars().filter(char::is_ascii_digit).count() <= 2
}

/// Column `col` in the question of its pick: `'Secret'`, or `3` when its header cannot be
/// shown (or there is none: a file whose first row is data).
fn column_name(p: &ImportPreview, col: usize) -> String {
    match p.headers.get(col).filter(|h| header_is_name(h)) {
        Some(h) => format!("'{h}'"),
        None => (col + 1).to_string(),
    }
}

fn format_name(f: Format) -> &'static str {
    match f {
        Format::Csv => "csv",
        Format::Tsv => "tsv",
        Format::Json => "json",
        Format::Env => "env",
    }
}

fn format_label(f: Format) -> &'static str {
    match f {
        Format::Csv => "CSV",
        Format::Tsv => "TSV",
        Format::Json => "JSON",
        Format::Env => ".env",
    }
}

/// What was detected: `CSV, 150 rows, columns: project, env, public_key, secret_key`.
fn describe(p: &ImportPreview) -> String {
    let n = p.rows.len();
    let mut s = format!("{}, {n} {}", format_label(p.format), if n == 1 { "row" } else { "rows" });
    let cols = p.mapping.as_ref().map_or(0, |m| m.columns.len());
    if !p.headers.is_empty() {
        let names: Vec<String> = (0..cols).map(|i| p.headers.get(i).filter(|h| header_is_name(h)).cloned().unwrap_or_else(|| format!("column {}", i + 1))).collect();
        s += &format!(", columns: {}", names.join(", "));
    } else if cols > 0 {
        s += &format!(", {cols} columns without names");
    }
    if let Some(pat) = p.env_pattern.as_ref().filter(|_| p.format == Format::Env) {
        s += &format!(", names: {pat}");
    }
    s
}

/// The pick that says what was detected: Continue, Change format..., Change column mapping...
fn detected(wb: &mut Workbench) {
    let Some(p) = ui(wb).preview.clone() else { return };
    ui(wb).stage = Stage::Mapping;
    let items = vec![item(CONTINUE, "continue"), item(CHANGE_FORMAT, "format"), item(CHANGE_MAPPING, "mapping")];
    step_pick(wb, &describe(&p), items, move |wb, _cx, it| match it.id.as_str() {
        "continue" => show_preview(wb),
        "format" => change_format(wb, p.format),
        _ if p.format == Format::Env => env_pattern(wb),
        _ => ask_columns(wb, (0..p.mapping.as_ref().map_or(0, |m| m.columns.len())).collect()),
    });
}

fn change_format(wb: &mut Workbench, current: Format) {
    let items = [Format::Csv, Format::Tsv, Format::Json, Format::Env]
        .into_iter()
        .map(|f| QuickItem { label: format_label(f).into(), description: if f == current { "current".into() } else { String::new() }, id: format_name(f).into(), ..QuickItem::default() })
        .collect();
    step_pick(wb, "Format", items, move |wb, _cx, it| {
        let f = match it.id.as_str() {
            "csv" => Format::Csv,
            "tsv" => Format::Tsv,
            "json" => Format::Json,
            _ => Format::Env,
        };
        if f == current {
            detected(wb);
        } else {
            remap(wb, Some(f), None, None, Next::Fresh);
        }
    });
}

/// The `.env` name pattern, prefilled with the one in use (the proposed one at first).
fn env_pattern(wb: &mut Workbench) {
    let initial = ui(wb).preview.as_ref().and_then(|p| p.env_pattern.clone()).unwrap_or_default();
    step_prompt(wb, "Name pattern", &initial, |wb, _cx, text| remap(wb, None, None, Some(text.trim().to_string()), Next::Detected));
}

/// One pick per column in `left` ("Column '<header>' is:"); each answer sends `ImportRemap`.
fn ask_columns(wb: &mut Workbench, mut left: Vec<usize>) {
    let Some(p) = ui(wb).preview.clone() else { return };
    let template = st(wb).snap.as_ref().and_then(|s| s.connections.template(&p.template).cloned());
    let (Some(t), Some(mapping)) = (template, p.mapping.clone()) else { return detected(wb) };
    if left.is_empty() {
        return detected(wb);
    }
    let col = left.remove(0);
    if col >= mapping.columns.len() {
        return ask_columns(wb, left);
    }
    let name = column_name(&p, col);
    let current = mapping.columns.get(col).cloned().unwrap_or(Column::Ignore);
    let choices = column_choices(&t);
    let items = choices
        .iter()
        .enumerate()
        .map(|(i, (label, c))| QuickItem { label: label.clone(), description: if *c == current { "current".into() } else { String::new() }, id: i.to_string(), ..QuickItem::default() })
        .collect();
    step_pick(wb, &format!("Column {name} is:"), items, move |wb, _cx, it| {
        let Some((_, c)) = it.id.parse::<usize>().ok().and_then(|i| choices.get(i)).cloned() else { return };
        let mut m = mapping;
        if let Some(slot) = m.columns.get_mut(col) {
            *slot = c.clone();
        }
        if c == Column::Title {
            let initial = m.title_pattern.clone().unwrap_or_else(|| if t.has_projects { "{project} {env}".into() } else { "{env}".into() });
            step_prompt(wb, "Title pattern", &initial, move |wb, _cx, text| {
                m.title_pattern = Some(text.trim().to_string());
                remap(wb, None, Some(m), None, Next::Columns(left));
            });
            return;
        }
        remap(wb, None, Some(m), None, Next::Columns(left));
    });
}

/// What a column can be: project, environment, each auth field, label, base_url, each
/// `var.<name>`, a title to split, nothing.
fn column_choices(t: &Template) -> Vec<(String, Column)> {
    let mut v = Vec::new();
    if t.has_projects {
        v.push(("project".to_string(), Column::Project));
    }
    v.push(("environment".to_string(), Column::Env));
    for f in t.auth_fields() {
        v.push((f.to_string(), Column::Field(f.to_string())));
    }
    v.push(("label".to_string(), Column::Label));
    v.push(("base_url".to_string(), Column::BaseUrl));
    for var in &t.vars {
        v.push((format!("var.{var}"), Column::Var(var.clone())));
    }
    v.push((TITLE_ITEM.to_string(), Column::Title));
    v.push(("Ignore".to_string(), Column::Ignore));
    v
}

/// What follows a remap's preview.
enum Next {
    /// Another format: as a new parse.
    Fresh,
    Detected,
    /// The column picks still to ask.
    Columns(Vec<usize>),
}

/// `ImportRemap` of the open import. A refused remap keeps the import as it was.
fn remap(wb: &mut Workbench, format: Option<Format>, mapping: Option<Mapping>, env_pattern: Option<String>, next: Next) {
    let Some(import) = ui(wb).preview.as_ref().map(|p| p.import) else { return };
    send(wb, Command::ImportRemap { import, format, mapping, env_pattern }, move |wb, _cx, r| {
        // discarded meanwhile, or another import
        if ui(wb).preview.as_ref().map(|p| p.import) != Some(import) {
            return;
        }
        match r {
            Ok(Outcome::Preview(p)) => match next {
                Next::Fresh => got_preview(wb, *p, true),
                Next::Detected => got_preview(wb, *p, false),
                Next::Columns(left) => {
                    ui(wb).preview = Some(*p);
                    ask_columns(wb, left);
                }
            },
            Ok(_) => {}
            Err(f) if f.code == FailureCode::Gone => {
                ui(wb).preview = None;
                ui(wb).stage = Stage::Source;
                fail(wb, &f);
            }
            Err(f) => {
                fail(wb, &f);
                detected(wb);
            }
        }
    });
}

/// A preview row's tag: "New", "Replaces keys", "Unchanged", "Error: <reason>".
fn status_tag(s: &Status) -> (String, Tone) {
    match s {
        Status::New => ("New".into(), Tone::Good),
        Status::Replaces => ("Replaces keys".into(), Tone::Warning),
        Status::Unchanged => ("Unchanged".into(), Tone::Muted),
        Status::Error(why) => (format!("Error: {why}"), Tone::Danger),
    }
}

/// The rows of the details: per row its name and status, then its fields by length.
fn detail_rows(rows: &[PreviewRow]) -> Vec<DetailRow> {
    let mut v = Vec::with_capacity(rows.len() * 2);
    for r in rows {
        let (tag, tone) = status_tag(&r.status);
        v.push(DetailRow::head(r.display.clone(), Some((tag.as_str(), tone))));
        v.push(DetailRow::line(r.fields_text(), Tone::Muted));
    }
    v
}

/// What a choice of the preview does.
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Import,
    Discard,
}

/// With nothing importable the only button is Close; Cancel, Escape and Close discard.
fn choice(importable: bool, button: usize) -> Choice {
    if importable && button == 0 { Choice::Import } else { Choice::Discard }
}

/// The preview modal: names and lengths only. Cancel is the default.
fn show_preview(wb: &mut Workbench) {
    let Some(p) = ui(wb).preview.clone() else { return };
    let u = ui(wb);
    u.stage = Stage::Preview;
    u.test_first.set(false);
    let test_first = u.test_first.clone();
    let s = p.summary;
    let n = s.new + s.replace;
    let importable = n > 0;
    let bullets = vec![
        (s.to_string(), if s.errors > 0 { Tone::Warning } else { Tone::Normal }),
        ((if p.path.is_some() { FROM_FILE } else { FROM_CLIPBOARD }).to_string(), Tone::Muted),
    ];
    let mut summary = Summary::new(bullets, "", detail_rows(&p.rows));
    summary.expanded = true;
    let buttons: &[&str] = if importable { &["Import", "Cancel"] } else { &["Close"] };
    let cancel = buttons.len() - 1;
    let m = Modal::new(&format!("Import {n} key sets into {}?", p.template), &s.to_string(), buttons, cancel, move |wb, cx, c| match choice(importable, c) {
        Choice::Import => apply(wb, cx),
        Choice::Discard => discard(wb),
    })
    .with_summary(summary)
    .with_check(TEST_FIRST, test_first)
    .check_enabled(p.can_test);
    wb.show_modal(m);
}

/// Import (the preview's first button): `ImportApply`, and with the check row on its tests
/// first.
fn apply(wb: &mut Workbench, _cx: &mut Cx) {
    ui(wb).stage = Stage::Applying;
}

/// Register this part's commands: Import Keys (palette).
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    wb.commands.register(Cmd::new("connections.importKeys", "Import Connection Keys...", import_keys).category("Connections"));
}

/// `/connections/import`: the stage, the template, and the preview's format and counts
/// (never a value, never the file's path).
pub fn dump(wb: &Workbench) -> Value {
    let u = &wb.agent.custom.connections.import;
    let p = u.preview.as_ref();
    json!({
        "stage": u.stage.name(),
        "template": (!u.template.is_empty()).then_some(u.template.as_str()),
        "format": p.map(|p| format_name(p.format)),
        "summary": p.map(|p| json!({"total": p.summary.total, "new": p.summary.new, "replace": p.summary.replace, "unchanged": p.summary.unchanged, "errors": p.summary.errors})),
        "rows": p.map_or(0, |p| p.rows.len()),
        "last": Value::Null,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_way_out_but_import_discards() {
        assert_eq!(choice(true, 0), Choice::Import);
        assert_eq!(choice(true, 1), Choice::Discard, "Cancel, and Escape");
        assert_eq!(choice(false, 0), Choice::Discard, "Close");
    }

    #[test]
    fn only_name_like_headers_are_shown() {
        for h in ["project", "Secret", "public_key", "var.region", "Base URL", "env2"] {
            assert!(header_is_name(h), "{h}");
        }
        for h in ["pk-zq7canary-00-stage-0001", "sk+abc", "abc=", "", "a".repeat(41).as_str(), "key 123"] {
            assert!(!header_is_name(h), "{h}");
        }
    }

    #[test]
    fn row_keys_name_their_template() {
        assert_eq!(template_of_key("t:catalogs").as_deref(), Some("catalogs"));
        assert_eq!(template_of_key("p:catalogs/catalog").as_deref(), Some("catalogs"));
        assert_eq!(template_of_key("i:catalogs/catalog/stage").as_deref(), Some("catalogs"));
        assert_eq!(template_of_key("x:catalogs"), None);
        assert_eq!(template_of_key("t:"), None);
    }
}

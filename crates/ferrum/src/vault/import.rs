//! Import Keys: the source (a file, or the clipboard), the format and the column mapping,
//! and the masked preview; dumped as `/vault/import`.
//!
//! * The file is read once, by the service (`ImportParse`): it is never opened as a
//!   document, never added to recent files, never in the session or the journal. Its path
//!   stays in memory (`last_path`) and nowhere else. The file dialog is always the local
//!   one, also in a remote window: keys never go to a remote host.
//! * The service keeps the bytes and the values under the import's id; this side keeps only
//!   the preview (names, statuses and lengths). Every way out of the flow (Cancel, Escape,
//!   Close, a step cancelled with Escape, a new import) sends `ImportDiscard` once: the
//!   preview is taken when it is sent. Import sends `ImportApply` (through a test run of
//!   [`testing::start_run`] when "Test new keys first" is on): the service closes the import
//!   when it writes; a cancelled or failed apply sends `ImportDiscard` too.
//! * After an import from a file a notification says it can be deleted, with the button
//!   Move File to Trash (`vault.moveFileToTrash`), which acts only on the file of the
//!   last import (`last_path`) and only when clicked; the trash is used on a thread of its
//!   own (never unlinked, never on the UI thread).
//! * Also here: Export Templates (No Keys)... and Forget All Keys....

use super::testing::{self, Origin, Scope};
use super::unlock::{with_vault, with_vault_or};
use super::{fail, send, st};
use crate::modal::{DetailRow, Modal, Summary, Tone};
use crate::notify::{Level, ToastAction};
use crate::quick_input::QuickItem;
use crate::workbench::Workbench;
use ferrum_vault::import::{Column, Format, Mapping, PreviewRow, Source, Status};
use ferrum_vault::model::{Reference, Template};
use ferrum_vault::service::{Command, Failure, FailureCode, ImportPreview, ImportSource, Outcome, VaultState};
use ferrum_gfx::Cx;
use serde_json::{Value, json};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError};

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
/// The key of the notification an import ends with (a new import's replaces it).
pub const TOAST_KEY: &str = "vault.import";
const MOVE_TO_TRASH: &str = "Move File to Trash";
/// `vault.moveFileToTrash` with another path than the last import's.
const NOT_THE_IMPORT: &str = "Only the file of the last import can be moved to the trash.";
/// A test-first Import while another test run goes.
const BUSY: &str = "A test run is in progress; the import was not applied. Import the file again when it ends.";
const EXPORT_PROMPT: &str = "Export templates to (a file path)";
const EXPORT_NAME: &str = "ferrum-connections-templates.json";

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
    /// The file of the last import that wrote (memory only: never written anywhere); the
    /// one file Move File to Trash acts on. Cleared once it is moved.
    pub last_path: Option<PathBuf>,
    /// What the last import wrote (`/vault/import/last`).
    pub last: Option<LastImport>,
    /// Counts the flows and parses started: an answer to an older one is discarded.
    generation: u64,
    /// `ImportDiscard`s sent (`/vault/import/discarded`: each import's is sent once).
    pub discarded: u64,
    /// A Move File to Trash in progress: its thread's answer (the notification's text).
    trash: Option<Receiver<(Level, String)>>,
}

/// What the last import wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastImport {
    pub imported: usize,
    pub failed_tests: usize,
    pub vault_writes: u64,
    /// The file (None: the clipboard).
    pub path: Option<PathBuf>,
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
    super::pick(wb, "", items, on_pick);
    escape_discards(wb, message);
}

/// A step of the open import: a prompt. Escape discards the import.
fn step_prompt(wb: &mut Workbench, message: &str, initial: &str, on_accept: impl FnOnce(&mut Workbench, &mut Cx, String) + 'static) {
    super::prompt(wb, message, initial, Some(0..initial.len()), on_accept);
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
    u.discarded += 1;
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

/// `vault.importKeys {"key"?, "template"?, "path"?, "source"?: "clipboard"}`.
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
            super::pick(wb, "Import keys into", items, move |wb, cx, it| {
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
            super::pick(wb, "Import keys from", items, |wb, cx, it| match it.id.as_str() {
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
    with_vault(wb, cx, move |wb, _cx| parse(wb, ImportSource::File(path)));
}

/// The clipboard's text as the source (moved into the command, wiped by the service).
fn paste(wb: &mut Workbench, cx: &mut Cx) {
    let Some(text) = cx.clipboard_get().filter(|t| !t.trim().is_empty()) else {
        wb.notify(Level::Info, "The clipboard has no text.");
        return;
    };
    parse(wb, ImportSource::Bytes(Source::from_bytes(text.into_bytes())));
}

fn parse(wb: &mut Workbench, source: ImportSource) {
    let u = ui(wb);
    u.stage = Stage::Parsing;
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

/// The rows of the details: per row its name and status, then its fields by length. The rows
/// that move a sealed address (the service's own `moves`) come first, the others in the file's
/// order.
fn detail_rows(rows: &[PreviewRow]) -> Vec<DetailRow> {
    let mut v = Vec::with_capacity(rows.len() * 2);
    let mut order: Vec<&PreviewRow> = rows.iter().collect();
    order.sort_by_key(|r| !r.moves);
    for r in order {
        let (tag, tone) = status_tag(&r.status);
        v.push(DetailRow::head(r.display.clone(), Some((tag.as_str(), tone))));
        v.push(DetailRow::line(r.fields_text(), Tone::Muted));
        // a base URL the row changes, for review
        // the file's text revealed and bounded, as every such text in the view
        if let Some((was, now)) = &r.base_url {
            v.push(DetailRow::line(format!("base URL: {} \u{2192} {}", file_text(was), file_text(now)), Tone::Warning));
        }
        // the base's variables the row changes
        for c in &r.vars_changed {
            v.push(DetailRow::line(format!("variable {}", file_text(c)), Tone::Warning));
        }
    }
    v
}

/// Characters of one value of the import file a preview line shows; the rest is cut with "…".
const VALUE_CHARS: usize = 200;

/// A value of the import file as a preview line shows it: control, bidi and zero-width
/// characters and line breaks made visible (`actions::shown_text`), at most [`VALUE_CHARS`].
fn file_text(s: &str) -> String {
    let t = super::actions::shown_text(s);
    if t.chars().count() <= VALUE_CHARS {
        return t;
    }
    let mut out: String = t.chars().take(VALUE_CHARS).collect();
    out.push('\u{2026}');
    out
}

/// The preview's line about rows that change a base URL: None when none does.
fn base_moves(rows: &[PreviewRow]) -> Option<String> {
    let n = rows.iter().filter(|r| r.base_url.is_some()).count();
    (n > 0).then(|| format!("{n} {} a base URL: the template's folder switches and read grants are turned off if an address moves", if n == 1 { "row changes" } else { "rows change" }))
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
    let mut bullets = vec![
        (s.to_string(), if s.errors > 0 { Tone::Warning } else { Tone::Normal }),
        ((if p.path.is_some() { FROM_FILE } else { FROM_CLIPBOARD }).to_string(), Tone::Muted),
    ];
    if let Some(m) = base_moves(&p.rows) {
        bullets.insert(1, (m, Tone::Warning));
    }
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
    super::show_modal(wb, m);
}

/// Import (the preview's first button): `ImportApply`; with the check row on, through a test
/// run of the rows it would write ("Testing 37 of 150", Cancel). The preview is taken: from
/// here the import ends in [`applied`].
fn apply(wb: &mut Workbench, cx: &mut Cx) {
    let u = ui(wb);
    let Some(p) = u.preview.take() else { return };
    let import = p.import;
    // every way the vault does not become usable (a prompt cancelled, also after a wrong
    // passphrase; Set Passphrase cancelled; a failed vault): the import ends
    let abort = move |wb: &mut Workbench| discard_import(wb, import);
    if !(u.test_first.get() && p.can_test) {
        u.stage = Stage::Applying;
        let then = move |wb: &mut Workbench, cx: &mut Cx| send_apply(wb, cx, import, None, None);
        return with_vault_or(wb, cx, then, abort);
    }
    // no prompt for the vault when the tests cannot run anyway
    if testing::running(wb) {
        return busy(wb, import);
    }
    ui(wb).stage = Stage::Testing;
    let refs: Vec<Reference> = p.rows.iter().filter(|r| matches!(r.status, Status::New | Status::Replaces)).filter_map(|r| r.reference.clone()).collect();
    let scope = Scope { refs, what: p.template.clone() };
    let then = move |wb: &mut Workbench, cx: &mut Cx| send_apply(wb, cx, import, None, Some(scope));
    with_vault_or(wb, cx, then, abort);
}

/// Send `ImportApply` with `seen` (the digest of a review shown), through a test run of
/// `test`'s rows when there is one; the answer goes to [`applied`].
fn send_apply(wb: &mut Workbench, cx: &mut Cx, import: u64, seen: Option<String>, test: Option<Scope>) {
    match test {
        None => {
            ui(wb).stage = Stage::Applying;
            send(wb, Command::ImportApply { import, seen: seen.clone(), test_first: false }, move |wb, cx, r| applied(wb, cx, import, seen.is_some(), None, r));
        }
        Some(scope) => {
            ui(wb).stage = Stage::Testing;
            let again = scope.clone();
            let reviewed = seen.is_some();
            // `then` gets every way it does not start: a run in progress, the service stopped
            testing::start_run(wb, cx, scope, Origin::Import { import, seen, then: Box::new(move |wb, cx, r| applied(wb, cx, import, reviewed, Some(again), r)) });
        }
    }
}

/// A test-first Import while another test run goes: not applied, and said so.
fn busy(wb: &mut Workbench, import: u64) {
    wb.notify(Level::Info, BUSY);
    discard_import(wb, import);
}

/// Drop an import that was handed to `ImportApply` (its preview is gone already).
fn discard_import(wb: &mut Workbench, import: u64) {
    let u = ui(wb);
    u.stage = Stage::Source;
    u.discarded += 1;
    send(wb, Command::ImportDiscard { import }, |wb, _cx, r| {
        if let Err(f) = r {
            fail(wb, &f);
        }
    });
}

/// The answer of `ImportApply`. Written: the notification and `last`. A cancelled test run
/// (nothing written) or a failure: the import is discarded.
/// A template (or instance settings) the sealed copy does not hold: the review step first;
/// Continue applies again with its digest (`test`: through the same test run), Cancel
/// discards the import; nothing was written. `reviewed`: this answers a send with a digest.
fn applied(wb: &mut Workbench, _cx: &mut Cx, import: u64, reviewed: bool, test: Option<Scope>, r: Result<Outcome, Failure>) {
    ui(wb).stage = Stage::Source;
    match r {
        Ok(Outcome::NeedsReview { drift, digest }) => {
            let template = ui(wb).template.clone();
            super::actions::review_step(wb, &template, &drift, digest, reviewed, move |wb, cx, d| send_apply(wb, cx, import, Some(d), test), move |wb| discard_import(wb, import));
        }
        Ok(Outcome::Imported { report, failed_tests, vault_writes, path }) => {
            let imported = report.new + report.replaced;
            let template = ui(wb).template.clone();
            let inside = path.as_deref().is_some_and(|p| inside_folder(wb, p));
            let (level, text) = imported_text(&template, imported, failed_tests, path.as_deref(), inside);
            let actions = match &path {
                Some(p) if imported > 0 => vec![ToastAction::new(MOVE_TO_TRASH, "vault.moveFileToTrash", json!({"path": p.to_string_lossy()}))],
                _ => Vec::new(),
            };
            let u = ui(wb);
            u.last_path = path.clone().filter(|_| imported > 0);
            u.last = Some(LastImport { imported, failed_tests, vault_writes, path });
            // not `notify`: the path is the user's own, but it stays out of the app's log
            wb.toasts.push_keyed(TOAST_KEY, level, &text, actions, true);
        }
        // the tests were cancelled: nothing was written
        Ok(_) => discard_import(wb, import),
        Err(f) if f.code == FailureCode::Invalid && f.message == testing::IN_PROGRESS => busy(wb, import),
        Err(f) => {
            fail(wb, &f);
            // the import is still open in the service unless it is gone, or the service
            // stopped (a discard would only start a new one)
            if f.code != FailureCode::Gone && f.message != super::STOPPED {
                discard_import(wb, import);
            }
        }
    }
}

/// "1 key set" / "3 key sets".
fn key_sets(n: usize) -> String {
    if n == 1 { "1 key set".into() } else { format!("{n} key sets") }
}

/// The notification an import ends with: what it wrote, what failed its test, and for a file
/// that it can be deleted now (and a warning when it is inside the open folder).
fn imported_text(template: &str, imported: usize, failed_tests: usize, path: Option<&Path>, inside: bool) -> (Level, String) {
    let mut s = if imported == 0 { format!("No key sets were imported into {template}.") } else { format!("Imported {} into {template}.", key_sets(imported)) };
    if let Some(p) = path.filter(|_| imported > 0) {
        s += &format!(" Ferrum did not keep the file. You can delete {} now.", p.display());
    }
    if failed_tests > 0 {
        s += &format!(" {} failed the test and {} not imported.", key_sets(failed_tests), if failed_tests == 1 { "was" } else { "were" });
    }
    if inside && imported > 0 {
        s += " This file is inside your project folder; make sure it is not committed.";
    }
    (if imported == 0 { Level::Warning } else { Level::Info }, s)
}

/// Is `p` inside the open (local) folder?
fn inside_folder(wb: &Workbench, p: &Path) -> bool {
    wb.workspace.as_ref().and_then(|w| w.local_root()).is_some_and(|root| ferrum_platform::paths::starts_with(p, &root))
}

/// `vault.moveFileToTrash {"path"}`: the notification's button. Acts only on the file
/// of the last import, and only on that path: anything else is refused. The trash is used on
/// a thread of its own; its answer comes back through [`on_wake`].
fn move_to_trash(wb: &mut Workbench, _cx: &mut Cx, a: &Value) {
    let given = a.get("path").and_then(Value::as_str).map(PathBuf::from);
    let last = ui(wb).last_path.clone();
    let Some(p) = last.filter(|l| given.as_deref() == Some(l.as_path())) else {
        wb.notify(Level::Info, NOT_THE_IMPORT);
        return;
    };
    if ui(wb).trash.is_some() {
        return;
    }
    ui(wb).last_path = None;
    wb.toasts.dismiss_key(TOAST_KEY);
    let (tx, rx) = std::sync::mpsc::channel();
    let waker = wb.waker.clone();
    let spawned = std::thread::Builder::new().name("ferrum-vault-trash".into()).spawn(move || {
        let _ = tx.send(trash_file(&p));
        waker();
    });
    match spawned {
        Ok(_) => ui(wb).trash = Some(rx),
        Err(_) => wb.notify(Level::Warning, "The file was not moved to the trash: no thread could be started."),
    }
}

/// Move the import's file to the trash (blocking: on the trash thread). The answer names the
/// file by its name only.
fn trash_file(p: &Path) -> (Level, String) {
    let name = p.file_name().map_or_else(|| "The file".to_string(), |n| n.to_string_lossy().into_owned());
    let not_moved = |why: &str| (Level::Warning, format!("{name} was not moved to the trash: {why}"));
    match p.symlink_metadata() {
        Err(_) => return not_moved("it no longer exists."),
        Ok(md) if !md.is_file() => return not_moved("it is not a file any more."),
        Ok(_) => {}
    }
    let Some(dir) = p.parent().and_then(|d| ferrum_platform::paths::canonicalize(d).ok()) else { return not_moved("its folder cannot be read.") };
    let op = ferrum_workspace::fsops::ResourceOp::Delete { path: dir.join(p.file_name().unwrap_or_default()), recursive: false, ignore_if_not_exists: false };
    match ferrum_workspace::fsops::apply(&op, &[dir]) {
        Ok(_) => (Level::Info, format!("Moved {name} to the trash.")),
        Err(_) => not_moved("the trash refused it."),
    }
}

/// The trash thread's answer (never blocks). True when it arrived.
pub fn on_wake(wb: &mut Workbench, _cx: &mut Cx) -> bool {
    // Switched off: no notification, and the thread's answer is not waited for (its sender fails).
    if !wb.features.on(crate::features::Feature::Vault) {
        ui(wb).trash = None;
        return false;
    }
    let Some(rx) = ui(wb).trash.as_ref() else { return false };
    match rx.try_recv() {
        Ok((level, text)) => {
            ui(wb).trash = None;
            wb.notify(level, &text);
            true
        }
        Err(TryRecvError::Empty) => false,
        Err(TryRecvError::Disconnected) => {
            ui(wb).trash = None;
            false
        }
    }
}

// --- Export Templates (No Keys)..., Forget All Keys... ------------------------------------

/// "2 templates and 156 instance names".
fn exported_text(templates: usize, instances: usize) -> String {
    let t = if templates == 1 { "1 template".to_string() } else { format!("{templates} templates") };
    let i = if instances == 1 { "1 instance name".to_string() } else { format!("{instances} instance names") };
    format!("Exported {t} and {i}. The file contains no keys.")
}

/// `vault.exportTemplates {"path"?}`: the path (asked for when not given; a relative
/// one is under the home folder), then `ExportTemplates`. No key is in the file.
fn export_templates(wb: &mut Workbench, _cx: &mut Cx, a: &Value) {
    let given = a.get("path").and_then(Value::as_str);
    // a given path is written at once only for a scripted test; anyone else's (a keybinding)
    // fills the prompt, where the user sees it
    if let Some(p) = given
        && st(wb).test_confirmed
    {
        return export_to(wb, p);
    }
    if let Some(p) = given {
        super::prompt(wb, EXPORT_PROMPT, p, None, |wb, _cx, text| export_to(wb, &text));
        return;
    }
    let home = dirs::home_dir().unwrap_or_default();
    let initial = home.join(EXPORT_NAME).to_string_lossy().into_owned();
    // the name is selected, without its extension
    let end = initial.len() - ".json".len();
    let start = initial.len() - EXPORT_NAME.len();
    super::prompt(wb, EXPORT_PROMPT, &initial, Some(start..end), |wb, _cx, text| export_to(wb, &text));
}

fn export_to(wb: &mut Workbench, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let p = PathBuf::from(text);
    let path = if p.is_absolute() { p } else { dirs::home_dir().unwrap_or_default().join(p) };
    send(wb, Command::ExportTemplates { path }, |wb, _cx, r| match r {
        Ok(_) => {
            let (t, i) = st(wb).snap.as_ref().map_or((0, 0), |s| (s.connections.templates.len(), s.connections.instances.len()));
            wb.notify(Level::Info, &exported_text(t, i));
        }
        Err(f) => fail(wb, &f),
    });
}

/// `vault.forgetAllKeys {"confirmed"?}`: ask (irreversible), then through the vault
/// `ForgetAllKeys`: every stored key goes, the templates and instances stay.
fn forget_all_keys(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    if super::pre_confirmed(wb, a) {
        return forget_all_now(wb, cx);
    }
    let detail = "Every stored key of every connection is removed from the vault. Templates and instances stay. This cannot be undone.";
    let m = Modal::new("Forget all keys?", detail, &["Forget All Keys", "Cancel"], 1, |wb, cx, c| {
        if c == 0 {
            forget_all_now(wb, cx);
        }
    })
    .irreversible(0);
    super::show_modal(wb, m);
}

fn forget_all_now(wb: &mut Workbench, cx: &mut Cx) {
    let go = |wb: &mut Workbench, _cx: &mut Cx| {
        send(wb, Command::ForgetAllKeys, |wb, _cx, r| match r {
            Ok(_) => wb.notify(Level::Info, "Every stored key was removed from the vault."),
            Err(f) => fail(wb, &f),
        });
    };
    // without a vault there is no key to forget (and no vault to create for it)
    if st(wb).snap.as_deref().is_some_and(|s| matches!(s.vault, VaultState::None { .. })) {
        go(wb, cx);
    } else {
        with_vault(wb, cx, go);
    }
}

/// Register this part's commands: Import Keys (palette).
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    wb.commands.register(Cmd::new("vault.importKeys", "Import Connection Keys...", import_keys).category("Vault"));
    wb.commands.register(Cmd::new("vault.moveFileToTrash", "Move Imported Key File to Trash", move_to_trash).hidden());
    wb.commands.register(Cmd::new("vault.exportTemplates", "Export Templates (No Keys)...", export_templates).category("Vault"));
    wb.commands.register(Cmd::new("vault.forgetAllKeys", "Forget All Keys...", forget_all_keys).category("Vault"));
}

/// `/vault/import`: the stage, the template, and the preview's format and counts
/// (never a value; the file's path only in `last`, after it was imported, as the
/// notification names it).
pub fn dump(wb: &Workbench) -> Value {
    let u = &wb.agent.custom.vault.import;
    let p = u.preview.as_ref();
    json!({
        "stage": u.stage.name(),
        "template": (!u.template.is_empty()).then_some(u.template.as_str()),
        "format": p.map(|p| format_name(p.format)),
        "summary": p.map(|p| json!({"total": p.summary.total, "new": p.summary.new, "replace": p.summary.replace, "unchanged": p.summary.unchanged, "errors": p.summary.errors})),
        "rows": p.map_or(0, |p| p.rows.len()),
        "discarded": u.discarded,
        "last": u.last.as_ref().map(|l| json!({"imported": l.imported, "failedTests": l.failed_tests, "vaultWrites": l.vault_writes, "path": l.path.as_ref().map(|p| p.display().to_string())})),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// the address and variable lines pass the import file's text revealed and
    /// bounded, as every other file- or agent-supplied text in the view.
    #[test]
    fn a_base_url_change_is_revealed_and_bounded() {
        let row = PreviewRow {
            line: 2,
            reference: None,
            display: "catalog / stage".into(),
            label: None,
            fields: Vec::new(),
            base_url: Some(("https://a.example/\u{202e}x".into(), format!("https://b.example/{}", "p".repeat(5000)))),
            moves: true, // (the new member)
            vars_changed: vec!["region: eu \u{2192} u\u{200b}s\n".into()],
            status: Status::Replaces,
        };
        let lines: Vec<String> = detail_rows(&[row]).iter().map(|d| d.text.clone()).collect();
        let joined = lines.join("\n");
        assert!(!joined.contains('\u{202e}') && !joined.contains('\u{200b}'), "control characters are revealed: {joined:?}");
        let base = lines.iter().find(|l| l.starts_with("base URL")).unwrap();
        assert!(base.chars().count() < 600, "the value is bounded: {} characters", base.chars().count());
        let var = lines.iter().find(|l| l.starts_with("variable")).unwrap();
        assert!(!var.contains('\n'), "{var:?}");
    }

    /// A row that changes a base URL shows it (old and new) in the details,
    /// and the preview says what applying it does.
    #[test]
    fn a_base_url_change_is_shown_for_review() {
        let row = |base: Option<(&str, &str)>| PreviewRow {
            line: 2,
            reference: None,
            display: "catalog / stage".into(),
            label: None,
            fields: Vec::new(),
            base_url: base.map(|(a, b)| (a.to_string(), b.to_string())),
            moves: base.is_some(), // (the new member)
            vars_changed: Vec::new(), // The new member
            status: Status::Replaces,
        };
        let mut moved = row(Some(("the template's", "https://evil.example/p")));
        moved.vars_changed = vec!["port: 8080 \u{2192} 9090".into()];
        let rows = [moved, row(None)];
        let lines: Vec<String> = detail_rows(&rows).iter().map(|d| d.text.clone()).collect();
        assert!(lines.iter().any(|l| l == "base URL: the template's \u{2192} https://evil.example/p"), "{lines:?}");
        assert_eq!(lines.iter().filter(|l| l.contains("base URL")).count(), 1);
        assert!(lines.iter().any(|l| l == "variable port: 8080 \u{2192} 9090"), "the variable is shown (N2): {lines:?}");
        assert!(base_moves(&rows).is_some_and(|m| m.starts_with("1 row changes a base URL")));
        assert_eq!(base_moves(&rows[1..]), None);
    }

    /// The rows that move a sealed address (the service's `moves`) come first
    /// in the details, with their address line, however far down the file they are.
    #[test]
    fn rows_that_move_an_address_come_first() {
        let rows: Vec<PreviewRow> = (1..=30)
            .map(|n| PreviewRow {
                line: n + 1,
                reference: None,
                display: format!("catalog-{n} / stage"),
                label: None,
                fields: Vec::new(),
                base_url: (n == 25).then(|| ("https://a.example/p".to_string(), "https://b.example/p".to_string())),
                moves: n == 25,
                vars_changed: Vec::new(),
                status: Status::Replaces,
            })
            .collect();
        let lines: Vec<String> = detail_rows(&rows).iter().map(|d| d.text.clone()).collect();
        assert_eq!(lines[0], "catalog-25 / stage", "{lines:?}");
        assert_eq!(lines[2], "base URL: https://a.example/p \u{2192} https://b.example/p", "{lines:?}");
        assert_eq!(lines[3], "catalog-1 / stage", "the others keep their order: {lines:?}");
        assert!(base_moves(&rows).is_some_and(|m| m.starts_with("1 row changes a base URL")), "the top bullet stays");
    }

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

//! Item providers and accept/cancel behaviour for each quick input mode.

use super::{PickCallback, PromptCallback, QuickInput, QuickItem, QuickMode, SecretCallback, SecretCheck};
use crate::secret_input::SecretInput;
use ferrum_vault::secret::SecretValue;
use crate::fuzzy::fuzzy_match;
use crate::icons::Icon;
use crate::workbench::{OpenOptions, Workbench};
use ferrum_gfx::Cx;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub fn open_commands(wb: &mut Workbench) {
    let q = QuickInput::new(QuickMode::Commands, "Type the name of a command to run.", ">");
    show(wb, q);
    refresh(wb);
}

pub fn open_files(wb: &mut Workbench, initial: &str) {
    let q = QuickInput::new(
        QuickMode::Files,
        "Search files by name (append : to go to line)",
        initial,
    );
    show(wb, q);
    refresh(wb);
}

pub fn open_goto_line(wb: &mut Workbench) {
    let q = QuickInput::new(QuickMode::GotoLine, "", ":");
    show(wb, q);
    refresh(wb);
}

pub fn open_themes(wb: &mut Workbench) {
    let original = wb.theme.name.clone();
    let mut q = QuickInput::new(
        QuickMode::Themes { original: original.clone() },
        "Select Color Theme (Up/Down Keys to Preview)",
        "",
    );
    q.computed_for = None;
    show(wb, q);
    refresh(wb);
    if let Some(q) = wb.quick.as_mut()
        && let Some(i) = q.items.iter().position(|it| it.id == original)
    {
        q.selected = i;
        q.move_selection(0);
    }
}

pub fn open_languages(wb: &mut Workbench) {
    let q = QuickInput::new(QuickMode::Languages, "Select Language Mode", "");
    show(wb, q);
    refresh(wb);
}

/// A generic list picker; `on_pick` runs with the chosen item.
pub fn open_pick(
    wb: &mut Workbench,
    placeholder: &str,
    items: Vec<QuickItem>,
    on_pick: impl FnOnce(&mut Workbench, &mut Cx, &QuickItem) + 'static,
) {
    let cb: PickCallback = Box::new(on_pick);
    let q = QuickInput::new(
        QuickMode::Pick {
            items,
            on_pick: Some(cb),
        },
        placeholder,
        "",
    );
    show(wb, q);
    refresh(wb);
}

/// A free-text prompt (Save As path, Go to folder...). `select` = byte range to pre-select.
pub fn open_prompt(
    wb: &mut Workbench,
    message: &str,
    initial: &str,
    select: Option<std::ops::Range<usize>>,
    on_accept: impl FnOnce(&mut Workbench, &mut Cx, String) + 'static,
) {
    let cb: PromptCallback = Box::new(on_accept);
    let mut q = QuickInput::new(QuickMode::Prompt { on_accept: Some(cb) }, "", initial);
    q.message = message.to_string();
    if let Some(r) = select {
        q.input.set_selection(r.start, r.end);
    }
    show(wb, q);
}

/// A secret step (a passphrase, a key): `message` is shown under the input, which paints one
/// "•" per character. Enter runs `check` on the value: an error replaces the message and keeps
/// the prompt; otherwise the prompt closes and `on_accept` gets the value. Escape, or closing
/// any other way, wipes it.
pub fn open_secret_prompt(
    wb: &mut Workbench,
    message: &str,
    check: Option<SecretCheck>,
    on_accept: impl FnOnce(&mut Workbench, &mut Cx, SecretValue) + 'static,
) {
    let cb: SecretCallback = Box::new(on_accept);
    let mut q = QuickInput::new(QuickMode::Secret { check, on_accept: Some(cb) }, "", "");
    q.message = message.to_string();
    q.input.set_focused(false);
    let mut secret = SecretInput::new();
    secret.set_focused(true);
    q.secret = Some(secret);
    show(wb, q);
}

/// Put `q` up in place of the quick input that is open. A secret step it replaces is
/// cancelled, never dropped unseen: its value is wiped and its `on_cancel` hook runs (so an
/// action waiting on a vault prompt says it did not run).
pub fn show(wb: &mut Workbench, q: QuickInput) {
    let Some(mut old) = wb.quick.replace(q) else { return };
    let Some(secret) = old.secret.as_mut() else { return };
    secret.wipe();
    let hook = old.hooks.on_cancel.take();
    drop(old);
    if let Some(h) = hook {
        h(wb);
    }
}

/// Split `file.rs:12:3` into (`file.rs`, Some((12, 3))).
pub fn split_line_suffix(text: &str) -> (&str, Option<(u32, u32)>) {
    let parts: Vec<&str> = text.rsplitn(3, ':').collect();
    let num = |s: &str| s.trim().parse::<u32>().ok();
    match parts.as_slice() {
        [c, l, rest] if num(l).is_some() && num(c).is_some() => {
            (rest, Some((num(l).unwrap_or(1), num(c).unwrap_or(1))))
        }
        [l, rest, ..] if num(l).is_some() => {
            let full_rest = &text[..text.len() - l.len() - 1];
            let _ = rest;
            (full_rest, Some((num(l).unwrap_or(1), 1)))
        }
        _ => {
            if let Some(stripped) = text.strip_suffix(':') {
                (stripped, None)
            } else {
                (text, None)
            }
        }
    }
}

fn rel_label(root: Option<&Path>, p: &Path) -> (String, String) {
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent = p.parent().unwrap_or(Path::new(""));
    let desc = match root.and_then(|r| parent.strip_prefix(r).ok()) {
        Some(rel) => rel.to_string_lossy().into_owned(),
        None => parent.to_string_lossy().into_owned(),
    };
    (name, desc)
}

/// Recompute items for the current text (and switch mode on `>` / `:` prefixes).
pub fn refresh(wb: &mut Workbench) {
    let Some(q) = wb.quick.as_mut() else { return };
    let text = q.text().to_string();
    // Prefix-driven mode switches, like VS Code's quick access.
    let switch = match &q.mode {
        QuickMode::Files if text.starts_with('>') => Some(QuickMode::Commands),
        QuickMode::Files if text.starts_with(':') => Some(QuickMode::GotoLine),
        QuickMode::Commands if !text.starts_with('>') => Some(QuickMode::Files),
        QuickMode::GotoLine if !text.starts_with(':') => Some(QuickMode::Files),
        _ => None,
    };
    if let Some(m) = switch {
        q.mode = m;
        q.message.clear();
        q.computed_for = None;
    }
    let mode_name = q.mode.name();
    if let Some(h) = q.hooks.on_change.clone() {
        h(wb, &text);
    }
    let items: Vec<QuickItem> = match mode_name {
        "commands" => command_items(wb, text.trim_start_matches('>').trim()),
        "files" => match file_items(wb, &text) {
            Some(v) => v,
            None => return,
        },
        "path" => {
            let (items, msg) = crate::dialogs::simple::items(wb, &text);
            if let Some(q) = wb.quick.as_mut() {
                q.message = msg;
            }
            items
        }
        "gotoLine" => {
            let msg = goto_message(wb, &text);
            if let Some(q) = wb.quick.as_mut() {
                q.message = msg;
                q.items.clear();
            }
            return;
        }
        "themes" => theme_items(&text),
        "languages" => language_items(wb, &text),
        "pick" => {
            let Some(q) = wb.quick.as_ref() else { return };
            let QuickMode::Pick { items, .. } = &q.mode else { return };
            filter_items(items, &text)
        }
        _ => Vec::new(),
    };
    if let Some(q) = wb.quick.as_mut() {
        let keep = q.computed_for.as_deref() == Some(text.as_str());
        q.set_items(items, keep);
        if text.trim().is_empty()
            && let Some(i) = q.preselect.as_ref().and_then(|id| q.items.iter().position(|it| &it.id == id))
        {
            q.selected = i;
            q.move_selection(0);
        }
        if !keep && matches!(q.mode, QuickMode::Path(_)) {
            crate::dialogs::simple::default_selection(q);
        }
        q.computed_for = Some(text);
    }
}

fn filter_items(items: &[QuickItem], text: &str) -> Vec<QuickItem> {
    let q = text.trim();
    let mut scored: Vec<(i32, QuickItem)> = items
        .iter()
        .filter_map(|it| {
            fuzzy_match(q, &it.label).map(|(s, idx)| {
                let mut it = it.clone();
                it.highlights = idx;
                (s, it)
            })
        })
        .collect();
    if !q.is_empty() {
        scored.sort_by_key(|s| std::cmp::Reverse(s.0));
        for (_, it) in scored.iter_mut() {
            it.group = None;
        }
    }
    scored.into_iter().map(|(_, it)| it).collect()
}

fn command_items(wb: &Workbench, q: &str) -> Vec<QuickItem> {
    let mut all: Vec<QuickItem> = wb
        .commands
        .iter()
        .filter(|c| c.palette)
        .filter(|c| c.palette_when.is_none_or(|when| when(wb)))
        // Agent Mode lists only the commands flagged for it.
        .filter(|c| wb.mode != crate::agent_mode::WindowMode::Agent || c.agent_mode)
        .map(|c| QuickItem {
            label: c.label(),
            keybinding: wb.keymap.label_for(&c.id),
            id: c.id.clone(),
            ..Default::default()
        })
        .collect();
    if q.is_empty() {
        all.sort_by(|a, b| a.label.cmp(&b.label));
        let mut recent = Vec::new();
        for id in &wb.recent_commands {
            if let Some(pos) = all.iter().position(|i| &i.id == id) {
                recent.push(all.remove(pos));
            }
        }
        if let Some(f) = recent.first_mut() {
            f.group = Some("recently used".into());
        }
        if let Some(f) = all.first_mut()
            && !recent.is_empty()
        {
            f.group = Some("other commands".into());
        }
        recent.extend(all);
        return recent;
    }
    let mut scored: Vec<(i32, QuickItem)> = all
        .into_iter()
        .filter_map(|mut it| {
            let (s, idx) = fuzzy_match(q, &it.label)?;
            it.highlights = idx;
            let bonus = if wb.recent_commands.contains(&it.id) { 50 } else { 0 };
            Some((s + bonus, it))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.label.cmp(&b.1.label)));
    scored.into_iter().map(|(_, it)| it).collect()
}

/// None = results for this query are still being computed (keep old items).
fn file_items(wb: &mut Workbench, text: &str) -> Option<Vec<QuickItem>> {
    let (query, _) = split_line_suffix(text.trim());
    let query = query.trim().to_string();
    let root = wb.workspace.as_ref().and_then(|w| w.local_root());
    if let Some(why) = wb.host.offline() {
        // The host's file index is out of reach: no results that look live.
        if let Some(q) = wb.quick.as_mut() {
            q.message = why;
        }
        return Some(Vec::new());
    }
    if query.is_empty() {
        let mut v = Vec::new();
        for p in &wb.recent_files {
            let (name, desc) = rel_label(root.as_deref(), p);
            v.push(QuickItem {
                label: name,
                description: desc,
                id: crate::host::path::item_id(&crate::host::HostPath::Local(p.clone())),
                icon: Some(Icon::Files),
                ..Default::default()
            });
        }
        if let Some(f) = v.first_mut() {
            f.group = Some("recently opened".into());
        }
        if let Some(q) = wb.quick.as_mut() {
            q.message = if v.is_empty() && wb.workspace.is_none() {
                "Open a folder to search its files (File > Open Folder).".into()
            } else {
                String::new()
            };
        }
        return Some(v);
    }
    let Some(ws) = wb.workspace.as_ref() else {
        // No folder: accept a typed path.
        let Some(p) = wb.host_path_arg(&query) else { return Some(Vec::new()) };
        return Some(vec![QuickItem {
            label: query.clone(),
            description: "open path".into(),
            id: crate::host::path::item_id(&p),
            ..Default::default()
        }]);
    };
    let computed_for = wb.quick.as_ref().and_then(|q| q.computed_for.clone());
    let changed_query = computed_for
        .as_deref()
        .map(|t| split_line_suffix(t.trim()).0.trim() != query)
        .unwrap_or(true);
    if changed_query {
        ws.finder.set_query(&query);
    }
    let version = ws.finder.results_version();
    let (rq, results) = ws.finder.results_with_query(60);
    if let Some(q) = wb.quick.as_mut() {
        q.finder_version = version;
        q.message.clear();
    }
    if rq != query {
        // Not ready yet; keep whatever is shown (but drop recent-files group view).
        return if changed_query && computed_for.is_none() {
            Some(Vec::new())
        } else {
            None
        };
    }
    let mut v = Vec::new();
    for m in results {
        let name_start = m.rel_path.rfind('/').map(|i| i + 1).unwrap_or(0);
        let label = m.rel_path[name_start..].to_string();
        let desc = if name_start > 0 {
            m.rel_path[..name_start - 1].to_string()
        } else {
            String::new()
        };
        let mut hl = Vec::new();
        let mut dhl = Vec::new();
        for &i in &m.match_indices {
            let i = i as usize;
            if i >= name_start {
                hl.push(i - name_start);
            } else {
                dhl.push(i);
            }
        }
        v.push(QuickItem {
            label,
            description: desc,
            highlights: hl,
            desc_highlights: dhl,
            id: crate::host::path::item_id(&m.path),
            icon: Some(Icon::Files),
            ..Default::default()
        });
    }
    if v.is_empty()
        && let Some(q) = wb.quick.as_mut() {
            q.message = if ws.finder.is_indexing() {
                "Searching...".into()
            } else {
                "No matching results".into()
            };
        }
    Some(v)
}

fn goto_message(wb: &Workbench, text: &str) -> String {
    let Some((doc, view)) = wb.active_doc_view() else {
        return "Open a text editor first to go to a line.".into();
    };
    let buf = &doc.buffer;
    let n = buf.len_lines();
    let rest = text.trim_start_matches(':').trim();
    if rest.is_empty() {
        let head = view.sels.primary().head;
        let p = buf.offset_to_point(head);
        return format!(
            "Current Line: {}, Character: {}. Type a line number between 1 and {} to navigate to.",
            p.row + 1,
            buf.slice(buf.line_start(p.row)..head).chars().count() + 1,
            n
        );
    }
    match parse_line_col(rest) {
        Some((l, c)) if c > 1 => format!("Go to line {l}, character {c}."),
        Some((l, _)) => format!("Go to line {l}."),
        None => format!("Type a line number between 1 and {n} to navigate to."),
    }
}

pub fn parse_line_col(s: &str) -> Option<(u32, u32)> {
    let mut it = s.split([':', ',']);
    let l = it.next()?.trim().parse::<u32>().ok()?;
    let c = it
        .next()
        .and_then(|c| c.trim().parse::<u32>().ok())
        .unwrap_or(1);
    Some((l, c))
}

fn theme_items(text: &str) -> Vec<QuickItem> {
    let themes = crate::theme::list_themes();
    let mut items: Vec<QuickItem> = Vec::new();
    let mut dark: Vec<QuickItem> = Vec::new();
    for t in themes {
        let it = QuickItem {
            label: t.name.clone(),
            id: t.name.clone(),
            ..Default::default()
        };
        if t.dark {
            dark.push(it);
        } else {
            items.push(it);
        }
    }
    if let Some(f) = items.first_mut() {
        f.group = Some("light themes".into());
    }
    if let Some(f) = dark.first_mut() {
        f.group = Some("dark themes".into());
    }
    items.extend(dark);
    filter_items(&items, text)
}

fn language_items(wb: &Workbench, text: &str) -> Vec<QuickItem> {
    let mut items: Vec<QuickItem> = wb
        .docs
        .registry
        .languages()
        .filter(|l| l.id != "markdown_inline")
        .map(|l| QuickItem {
            label: l.name.to_string(),
            description: format!("({})", l.id),
            id: l.id.to_string(),
            ..Default::default()
        })
        .collect();
    items.sort_by(|a, b| a.label.cmp(&b.label));
    filter_items(&items, text)
}

/// Enter pressed.
pub fn accept(wb: &mut Workbench, cx: &mut Cx) {
    let Some(mut q) = wb.quick.take() else { return };
    if matches!(q.mode, QuickMode::Path(_)) {
        crate::dialogs::simple::accept(wb, cx, q);
        return;
    }
    if let QuickMode::Secret { check, on_accept } = &mut q.mode {
        let Some(secret) = q.secret.as_mut() else { return };
        if let Some(Err(reason)) = check.map(|f| secret.check(f)) {
            q.message = reason;
            wb.quick = Some(q);
        } else if let Some(cb) = on_accept.take() {
            let value = secret.take();
            drop(q);
            cb(wb, cx, value);
        }
        cx.request_redraw();
        return;
    }
    let item = q.selected_item().cloned();
    let text = q.text().to_string();
    match &mut q.mode {
        QuickMode::Commands => {
            if let Some(it) = item {
                wb.run_command(cx, &it.id, &Value::Null);
            }
        }
        QuickMode::Files => {
            let (query, pos) = split_line_suffix(text.trim());
            let path = match item {
                Some(it) => crate::host::path::parse_item_id(&it.id),
                None if !query.trim().is_empty() && !wb.host.is_remote() => {
                    let p = PathBuf::from(query.trim());
                    let p = match (wb.workspace.as_ref().and_then(|w| w.local_root()), p.is_absolute()) {
                        (Some(root), false) => root.join(p),
                        _ => p,
                    };
                    p.exists().then_some(crate::host::HostPath::Local(p))
                }
                None => None,
            };
            if let Some(p) = path {
                wb.open_host_file(
                    cx,
                    &p,
                    OpenOptions {
                        preview: false,
                        goto: pos,
                        ..Default::default()
                    },
                );
            }
        }
        QuickMode::GotoLine => {
            if let Some((l, c)) = parse_line_col(text.trim_start_matches(':').trim()) {
                wb.goto_line_col(l, c);
            }
        }
        QuickMode::Themes { .. } => {
            if let Some(it) = item {
                wb.set_theme(&it.id, true);
            }
        }
        QuickMode::Languages => {
            if let Some(it) = item
                && let Some(lang) = wb.docs.registry.by_id(&it.id)
            {
                wb.set_active_language(lang);
            }
        }
        QuickMode::Pick { on_pick, .. } => {
            if let (Some(it), Some(cb)) = (item, on_pick.take()) {
                cb(wb, cx, &it);
            }
        }
        QuickMode::Prompt { on_accept } => {
            if let Some(cb) = on_accept.take() {
                cb(wb, cx, text);
            }
        }
        QuickMode::Path(_) | QuickMode::Secret { .. } => {}
    }
    cx.request_redraw();
}

/// Escape / click outside.
pub fn cancel(wb: &mut Workbench, cx: &mut Cx) {
    if let Some(h) = wb.quick.as_ref().and_then(|q| q.hooks.on_cancel.clone()) {
        h(wb);
    }
    if let Some(mut q) = wb.quick.take() {
        if let QuickMode::Themes { original } = &q.mode {
            wb.set_theme(original, false);
        }
        // (dropping it wipes it too)
        if let Some(s) = q.secret.as_mut() {
            s.wipe();
        }
    }
    cx.request_redraw();
}

/// Live preview while moving through themes.
pub fn selection_moved(wb: &mut Workbench) {
    crate::dialogs::simple::moved(wb);
    if let Some((h, it)) = wb.quick.as_ref().and_then(|q| Some((q.hooks.on_move.clone()?, q.selected_item()?.clone()))) {
        h(wb, &it);
    }
    let Some(q) = wb.quick.as_ref() else { return };
    if let QuickMode::Themes { .. } = q.mode
        && let Some(it) = q.selected_item()
    {
        let name = it.id.clone();
        wb.set_theme(&name, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_suffix() {
        assert_eq!(split_line_suffix("main.rs:12"), ("main.rs", Some((12, 1))));
        assert_eq!(split_line_suffix("main.rs:12:4"), ("main.rs", Some((12, 4))));
        assert_eq!(split_line_suffix("main.rs"), ("main.rs", None));
        assert_eq!(split_line_suffix("main.rs:"), ("main.rs", None));
        assert_eq!(parse_line_col("12:3"), Some((12, 3)));
        assert_eq!(parse_line_col("7"), Some((7, 1)));
        assert_eq!(parse_line_col("x"), None);
    }
}

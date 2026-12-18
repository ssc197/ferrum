//! Navigation: go to definition / type definition / implementation / declaration,
//! references, document and workspace symbols, ctrl+click links, and the editor
//! navigation history (ctrl+alt+- / ctrl+shift+-) fed by every jump through `open_file` /
//! `goto_line_col` (quick open, go to line, LSP jumps, Problems panel, F8).

#[allow(unused_imports)]
use ferrum_lsp::Requests as _;
use super::links::{self, Target};
use super::state::{GotoKind, NavEntry, NavHistory, NavSeen, Pending};
use crate::docs::DocId;
use crate::notify::Level;
use crate::quick_input::{QuickHooks, QuickItem, open_pick};
use crate::workbench::{OpenOptions, Workbench};
use ferrum_gfx::{Cx, Event, MouseButton};
use ferrum_lsp::lsp_types::{Position, Range};
use crate::host::HostPath;
use ferrum_lsp::uri::parse_uri;
use ferrum_text::Selection;
use serde_json::Value;
use std::rc::Rc;

// ---------------------------------------------------------------------------- history
//
// VS Code's editor navigation history: a location is recorded when the active editor
// changes (opening a file from anywhere, a tab click, another editor group, closing the
// active tab), before every explicit jump (go to definition, Quick Open, go to line, the
// Problems panel), and when the caret moves more than 10 lines at once without an edit
// (Ctrl+End, a click far away). Typing and moving a line at a time are not recorded. An
// entry keeps its file path, so Back to a closed file reopens it.

fn current_location(wb: &Workbench) -> Option<NavEntry> {
    let (d, v) = wb.active_doc_view()?;
    let path = d.host_path()?;
    if !d.is_ready() {
        return None;
    }
    let b = &d.buffer;
    let head = v.sels.primary().head;
    let row = b.row_of(head);
    let col = b.slice(b.line_start(row)..head).chars().count() as u32 + 1;
    Some(NavEntry { path, line: row + 1, col, group: wb.active_group })
}

fn seen_now(wb: &Workbench) -> Option<NavSeen> {
    let entry = current_location(wb)?;
    let (d, v) = wb.active_doc_view()?;
    Some(NavSeen { view: v.id, version: d.buffer.version(), entry })
}

fn push(nav: &mut NavHistory, loc: NavEntry) {
    if nav.back.last() != Some(&loc) {
        nav.back.push(loc);
        if nav.back.len() > 50 {
            nav.back.remove(0);
        }
    }
    nav.forward.clear();
}

/// Lines the caret may move at once without being recorded (VS Code's 10).
const NEAR_LINES: u32 = 10;

/// Record the jumps that did not go through [`before_jump`]: another editor became active
/// (a tab click, a group focus, a closed tab), or the caret moved more than 10 lines in one
/// step that did not edit. Called after every event, and before every explicit jump.
pub fn observe(wb: &mut Workbench) {
    // A picker previews locations (Go to Symbol, Go to Line); only what it lands on counts,
    // and its accept goes through `before_jump`.
    if wb.quick.is_some() {
        return;
    }
    let now = seen_now(wb);
    let Ok(mut s) = wb.lsp.0.try_borrow_mut() else { return };
    let nav = &mut s.nav;
    let prev = std::mem::replace(&mut nav.seen, now.clone());
    if std::mem::take(&mut nav.resync) || nav.suppress {
        return;
    }
    let (Some(p), Some(n)) = (prev, now) else { return };
    let far = p.view == n.view && p.version == n.version && p.entry.line.abs_diff(n.entry.line) > NEAR_LINES;
    if p.view != n.view || far {
        push(nav, p.entry);
    }
}

/// Record the current location before a jump (hook in `open_file` / `goto_line_col`).
pub fn before_jump(wb: &mut Workbench) {
    observe(wb);
    let Ok(s) = wb.lsp.0.try_borrow_mut() else { return };
    if s.nav.suppress {
        return;
    }
    drop(s);
    let Some(loc) = current_location(wb) else { return };
    let Ok(mut s) = wb.lsp.0.try_borrow_mut() else { return };
    push(&mut s.nav, loc);
    s.nav.resync = true;
}

fn go_to_entry(wb: &mut Workbench, cx: &mut Cx, e: &NavEntry) {
    let group = (e.group < wb.groups.len()).then_some(e.group);
    wb.lsp.0.borrow_mut().nav.suppress = true;
    wb.open_host_file(cx, &e.path, OpenOptions { goto: Some((e.line, e.col)), group, ..Default::default() });
    let mut s = wb.lsp.0.borrow_mut();
    s.nav.suppress = false;
    s.nav.resync = true;
}

/// Whether Back (`back`) or Forward has somewhere to go: an entry other than where the
/// caret is. Read at paint time by the title bar's buttons.
pub fn can_navigate(wb: &Workbench, back: bool) -> bool {
    let cur = current_location(wb);
    let Ok(s) = wb.lsp.0.try_borrow() else { return false };
    let stack = if back { &s.nav.back } else { &s.nav.forward };
    stack.iter().any(|e| Some(e) != cur.as_ref())
}

/// `workbench.action.navigateBack` / `navigateForward`.
pub fn navigate(wb: &mut Workbench, cx: &mut Cx, back: bool) {
    observe(wb);
    let cur = current_location(wb);
    let target = {
        let mut s = wb.lsp.0.borrow_mut();
        let nav = &mut s.nav;
        let (from, to) = if back { (&mut nav.back, &mut nav.forward) } else { (&mut nav.forward, &mut nav.back) };
        // Skip entries equal to where we are.
        let mut t = from.pop();
        while t.is_some() && t == cur {
            t = from.pop();
        }
        if t.is_some()
            && let Some(c) = cur.clone()
        {
            to.push(c);
        }
        t
    };
    if let Some(t) = target {
        go_to_entry(wb, cx, &t);
    }
}

// ---------------------------------------------------------------------------- goto

pub fn goto(wb: &mut Workbench, kind: GotoKind) {
    wb.lsp.0.borrow_mut().click_fallback = None;
    let Some((doc, uri, _, _)) = super::active_tracked(wb) else {
        super::no_provider(wb, kind.noun());
        return;
    };
    let supported = super::has_cap(wb, doc, |c| match kind {
        GotoKind::Definition => c.definition_provider.is_some(),
        GotoKind::TypeDefinition => c.type_definition_provider.is_some(),
        GotoKind::Implementation => c.implementation_provider.is_some(),
        GotoKind::Declaration => c.declaration_provider.is_some(),
    });
    let ready = wb.lsp.0.borrow().caps_for_doc(doc).is_some();
    if ready && !supported {
        super::no_provider(wb, kind.noun());
        return;
    }
    let Some(head) = wb.active_view().map(|v| v.sels.primary().head) else { return };
    let Some(pos) = super::lsp_pos(wb, doc, head) else { return };
    super::request(wb, doc, Pending::Goto { kind }, |c| match kind {
        GotoKind::Definition => c.definition(&uri, pos),
        GotoKind::TypeDefinition => c.type_definition(&uri, pos),
        GotoKind::Implementation => c.implementation(&uri, pos),
        GotoKind::Declaration => c.declaration(&uri, pos),
    });
}

pub fn references(wb: &mut Workbench) {
    let Some((doc, uri, _, _)) = super::active_tracked(wb) else {
        super::no_provider(wb, "reference");
        return;
    };
    let Some(head) = wb.active_view().map(|v| v.sels.primary().head) else { return };
    let Some(pos) = super::lsp_pos(wb, doc, head) else { return };
    super::request(wb, doc, Pending::References, |c| c.references(&uri, pos, true));
}

/// Parse Location | Location[] | LocationLink[] into (path, range). `remote`: the URIs are
/// the remote host's (a definition in `~/.cargo/registry` is a remote file too).
pub fn parse_locations(v: &Value, remote: bool) -> Vec<(HostPath, Range)> {
    let one = |x: &Value| -> Option<(HostPath, Range)> {
        let (u, r) = if let Some(t) = x.get("targetUri") {
            (t, x.get("targetSelectionRange").or_else(|| x.get("targetRange"))?)
        } else {
            (x.get("uri")?, x.get("range")?)
        };
        let uri = parse_uri(u.as_str()?).ok()?;
        let path = super::backend::host_path_of(&uri, remote)?;
        let range: Range = serde_json::from_value(r.clone()).ok()?;
        Some((path, range))
    };
    let mut out: Vec<(HostPath, Range)> = match v {
        Value::Array(a) => a.iter().filter_map(one).collect(),
        Value::Object(_) => one(v).into_iter().collect(),
        _ => Vec::new(),
    };
    out.dedup();
    out
}

/// Jump to an LSP location (records history through `open_file`).
pub fn jump(wb: &mut Workbench, cx: &mut Cx, path: &HostPath, pos: Position) {
    wb.open_host_file(cx, path, OpenOptions { goto: Some((pos.line + 1, pos.character + 1)), ..Default::default() });
    // Exact UTF-16 column when the document is already loaded.
    if let Some(id) = wb.docs.by_host_path(&path.normalized())
        && wb.docs.get(id).is_some_and(|d| d.is_ready())
        && wb.active_doc_id() == Some(id)
    {
        wb.with_active(|v, d, m| {
            let off = d.buffer.lsp_to_offset(pos.line, pos.character);
            v.sels.set_single(Selection::cursor(off));
            v.reveal(d, m, true);
        });
    }
}

fn line_text(wb: &Workbench, path: &HostPath, line: u32) -> Option<String> {
    let id = wb.docs.by_host_path(&path.normalized())?;
    let d = wb.docs.get(id)?;
    if !d.is_ready() || line > d.buffer.max_row() {
        return None;
    }
    Some(d.buffer.line(line).trim().to_string())
}

fn location_items(wb: &Workbench, locs: &[(HostPath, Range)]) -> Vec<QuickItem> {
    let root = wb.workspace.as_ref().map(|w| w.root.clone());
    locs.iter()
        .map(|(p, r)| {
            let name = p.file_name().unwrap_or_default();
            let dir = p
                .parent()
                .map(|d| match &root {
                    Some(rt) => d.relative_to(rt).unwrap_or_else(|| d.display()),
                    None => d.display(),
                })
                .unwrap_or_default();
            let text = line_text(wb, p, r.start.line).unwrap_or_default();
            QuickItem {
                label: if text.is_empty() { format!("{name}:{}", r.start.line + 1) } else { text },
                description: format!("{name}:{}:{}  {dir}", r.start.line + 1, r.start.character + 1),
                id: format!("{}\u{0}{}\u{0}{}", crate::host::path::item_id(p), r.start.line, r.start.character),
                icon: Some(crate::icons::Icon::Files),
                ..Default::default()
            }
        })
        .collect()
}

fn parse_item_id(id: &str) -> Option<(HostPath, Position)> {
    let mut it = id.split('\u{0}');
    let p = crate::host::path::parse_item_id(it.next()?)?;
    let l = it.next()?.parse().ok()?;
    let c = it.next()?.parse().ok()?;
    Some((p, Position::new(l, c)))
}

fn word_at_caret(wb: &Workbench) -> String {
    wb.active_doc_view()
        .and_then(|(d, v)| d.buffer.word_range_at(v.sels.primary().head).map(|r| d.buffer.slice(r).into_owned()))
        .unwrap_or_default()
}

pub fn on_response(wb: &mut Workbench, cx: &mut Cx, p: Pending, result: Value) {
    match p {
        Pending::Goto { kind } => {
            let locs = parse_locations(&result, wb.host.is_remote());
            match locs.len() {
                0 => {
                    // Ctrl+click: Ferrum's own resolver and search, then the message
                    let fb = wb.lsp.0.borrow_mut().click_fallback.take();
                    match fb {
                        Some(fb) => fallback(wb, cx, fb),
                        None => {
                            let w = word_at_caret(wb);
                            status_message(wb, &format!("No {} found for '{w}'", kind.noun()));
                        }
                    }
                }
                1 => jump(wb, cx, &locs[0].0, locs[0].1.start),
                n => {
                    let items = location_items(wb, &locs);
                    open_pick(wb, &format!("{n} {}s", kind.noun()), items, |wb, cx, it| {
                        if let Some((p, pos)) = parse_item_id(&it.id) {
                            jump(wb, cx, &p, pos);
                        }
                    });
                }
            }
        }
        Pending::References => {
            let locs = parse_locations(&result, wb.host.is_remote());
            if locs.is_empty() {
                let w = word_at_caret(wb);
                wb.notify(Level::Info, &format!("No references found for '{w}'"));
                return;
            }
            let n = locs.len();
            let items = location_items(wb, &locs);
            open_pick(wb, &format!("{n} reference{}", if n == 1 { "" } else { "s" }), items, |wb, cx, it| {
                if let Some((p, pos)) = parse_item_id(&it.id) {
                    jump(wb, cx, &p, pos);
                }
            });
        }
        Pending::DocSymbols { doc } => show_document_symbols(wb, doc, &result),
        Pending::WorkspaceSymbols { query } => {
            let items = workspace_symbol_items(wb, &result);
            let ours = wb.quick.as_ref().is_some_and(|q| q.input.placeholder == WS_PLACEHOLDER && q.text().trim() == query.trim());
            if !ours {
                return;
            }
            if let Some(q) = wb.quick.as_mut()
                && let crate::quick_input::QuickMode::Pick { items: it, .. } = &mut q.mode
            {
                *it = items;
                q.computed_for = None;
                q.message = if it.is_empty() && !query.trim().is_empty() { "No matching workspace symbols".into() } else { String::new() };
            }
            crate::quick_input::refresh(wb);
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------- symbols

pub fn document_symbols(wb: &mut Workbench) {
    let Some((doc, uri, _, _)) = super::active_tracked(wb) else {
        super::no_provider(wb, "document symbol");
        return;
    };
    super::request(wb, doc, Pending::DocSymbols { doc }, |c| c.document_symbol(&uri));
}

struct Sym {
    name: String,
    detail: String,
    kind: u8,
    range: Range,
}

fn flatten(v: &Value, container: &str, out: &mut Vec<Sym>) {
    let Some(a) = v.as_array() else { return };
    for s in a {
        let name = s["name"].as_str().unwrap_or("").to_string();
        let kind = s["kind"].as_u64().unwrap_or(13) as u8;
        let range = if s.get("selectionRange").is_some() {
            serde_json::from_value::<Range>(s["selectionRange"].clone()).ok()
        } else {
            serde_json::from_value::<Range>(s["location"]["range"].clone()).ok()
        };
        let Some(range) = range else { continue };
        let detail = s["detail"]
            .as_str()
            .filter(|d| !d.is_empty())
            .map(str::to_owned)
            .or_else(|| s["containerName"].as_str().map(str::to_owned))
            .unwrap_or_else(|| container.to_string());
        out.push(Sym { name: name.clone(), detail, kind, range });
        if let Some(ch) = s.get("children") {
            flatten(ch, &name, out);
        }
    }
}

fn show_document_symbols(wb: &mut Workbench, doc: DocId, result: &Value) {
    crate::workbench::breadcrumbs::remember_outline(wb, doc, result);
    if wb.active_doc_id() != Some(doc) {
        return;
    }
    let mut syms = Vec::new();
    flatten(result, "", &mut syms);
    syms.sort_by_key(|s| (s.range.start.line, s.range.start.character));
    let items: Vec<QuickItem> = syms
        .iter()
        .map(|s| QuickItem {
            label: s.name.clone(),
            description: s.detail.lines().next().unwrap_or("").to_string(),
            id: format!("{}:{}:{}:{}", s.range.start.line, s.range.start.character, s.range.end.line, s.range.end.character),
            icon: Some(crate::icons::Icon::Symbol(s.kind)),
            ..Default::default()
        })
        .collect();
    // Remember where we were for cancel / history.
    if let Some(v) = wb.active_view() {
        let saved = (doc, v.sels.clone(), v.scroll.value());
        wb.lsp.0.borrow_mut().doc_symbols_restore = Some(saved);
    }
    let n = items.len();
    open_pick(wb, if n == 0 { "No symbols in this file" } else { "Go to symbol in editor (type to filter)" }, items, move |wb, _cx, it| {
        let saved = wb.lsp.0.borrow_mut().doc_symbols_restore.take();
        // Record the pre-preview location, then land on the symbol.
        if let Some((d, sels, scroll)) = saved
            && wb.active_doc_id() == Some(d)
        {
            let cur = wb.active_view().map(|v| (v.sels.clone(), v.scroll.value()));
            wb.with_active(|v, _, _| {
                v.sels = sels;
                v.scroll.jump(scroll);
            });
            before_jump(wb);
            if let Some((s2, sc2)) = cur {
                wb.with_active(|v, _, _| {
                    v.sels = s2;
                    v.scroll.jump(sc2);
                });
            }
        }
        preview_symbol(wb, &it.id, true);
    });
    if let Some(q) = wb.quick.as_mut() {
        q.hooks = QuickHooks {
            on_move: Some(Rc::new(|wb: &mut Workbench, it: &QuickItem| preview_symbol(wb, &it.id, false))),
            on_cancel: Some(Rc::new(|wb: &mut Workbench| {
                let saved = wb.lsp.0.borrow_mut().doc_symbols_restore.take();
                if let Some((d, sels, scroll)) = saved
                    && wb.active_doc_id() == Some(d)
                {
                    wb.with_active(|v, _, _| {
                        v.sels = sels;
                        v.scroll.jump(scroll);
                    });
                }
            })),
            on_change: None,
        };
    }
    // Preview the first item right away (VS Code does the same).
    if let Some(id) = wb.quick.as_ref().and_then(|q| q.selected_item().map(|i| i.id.clone())) {
        preview_symbol(wb, &id, false);
    }
}

/// Select the symbol's name range (`l:c:l:c`) in the active editor.
fn preview_symbol(wb: &mut Workbench, id: &str, select: bool) {
    let v: Vec<u32> = id.split(':').filter_map(|x| x.parse().ok()).collect();
    if v.len() != 4 {
        return;
    }
    wb.with_active(|view, d, m| {
        let a = d.buffer.lsp_to_offset(v[0], v[1]);
        let b = d.buffer.lsp_to_offset(v[2], v[3]);
        let _ = select;
        view.sels.set_single(Selection::new(a, b));
        view.reveal(d, m, true);
    });
}

pub const WS_PLACEHOLDER: &str = "Type the name of a symbol to open.";

pub fn workspace_symbols(wb: &mut Workbench) {
    let doc = wb.active_doc_id().filter(|id| wb.lsp.0.borrow().docs.contains_key(id));
    let doc = doc.or_else(|| wb.lsp.0.borrow().docs.keys().next().copied());
    let Some(doc) = doc else {
        super::no_provider(wb, "workspace symbol");
        return;
    };
    wb.lsp.0.borrow_mut().ws_symbols_query = None;
    open_pick(wb, WS_PLACEHOLDER, Vec::new(), |wb, cx, it| {
        if let Some((p, pos)) = parse_item_id(&it.id) {
            jump(wb, cx, &p, pos);
        }
    });
    if let Some(q) = wb.quick.as_mut() {
        q.hooks.on_change = Some(Rc::new(move |wb: &mut Workbench, text: &str| {
            let query = text.trim().to_string();
            {
                let mut s = wb.lsp.0.borrow_mut();
                if s.ws_symbols_query.as_deref() == Some(query.as_str()) {
                    return;
                }
                s.ws_symbols_query = Some(query.clone());
            }
            let q2 = query.clone();
            super::request(wb, doc, Pending::WorkspaceSymbols { query }, |c| c.workspace_symbol(&q2));
        }));
    }
    crate::quick_input::refresh(wb);
}

fn workspace_symbol_items(wb: &Workbench, v: &Value) -> Vec<QuickItem> {
    let root = wb.workspace.as_ref().map(|w| w.root.clone());
    let remote = wb.host.is_remote();
    let Some(a) = v.as_array() else { return Vec::new() };
    a.iter()
        .filter_map(|s| {
            let name = s["name"].as_str()?.to_string();
            let kind = s["kind"].as_u64().unwrap_or(13) as u8;
            let uri = parse_uri(s["location"]["uri"].as_str()?).ok()?;
            let path = super::backend::host_path_of(&uri, remote)?;
            let r: Option<Range> = serde_json::from_value(s["location"]["range"].clone()).ok();
            let pos = r.map(|r| r.start).unwrap_or_default();
            let rel = match &root {
                Some(rt) => path.relative_to(rt).unwrap_or_else(|| path.display()),
                None => path.display(),
            };
            let container = s["containerName"].as_str().unwrap_or("");
            Some(QuickItem {
                label: name,
                description: if container.is_empty() { rel } else { format!("{container}  {rel}") },
                id: format!("{}\u{0}{}\u{0}{}", crate::host::path::item_id(&path), pos.line, pos.character),
                icon: Some(crate::icons::Icon::Symbol(kind)),
                ..Default::default()
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------- mouse

/// What a Ctrl+click points at in the document `doc` at byte `off` (an import, a path, a
/// URL), from a window of lines around it (tree-sitter on ~35 lines: cheap per move).
fn link_target(wb: &Workbench, doc: DocId, off: usize) -> Option<(std::ops::Range<usize>, Target)> {
    let d = wb.docs.get(doc)?;
    if !d.is_ready() {
        return None;
    }
    let b = &d.buffer;
    let row = b.row_of(off);
    let start = b.line_start(row.saturating_sub(30));
    let end = b.line_end((row + 5).min(b.max_row()));
    let text = b.slice(start..end);
    let (r, t) = links::target_at(d.language, &text, off.checked_sub(start)?)?;
    Some((start + r.start..start + r.end, t))
}

/// ctrl+hover underlines the word or the import / path / URL (link), ctrl+click goes to
/// its definition or opens it ([`ctrl_click`]).
pub fn mouse_event(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    let m = wb.m;
    let (pos, mods, down) = match ev {
        Event::MouseMove { pos, mods } => (*pos, *mods, false),
        Event::MouseDown { button: MouseButton::Left, pos, mods, click_count: 1 } => (*pos, *mods, true),
        _ => return false,
    };
    if !mods.ctrl {
        if !down && wb.lsp.0.borrow().link.is_some() {
            wb.lsp.0.borrow_mut().link = None;
            cx.request_redraw();
        }
        return false;
    }
    let hit = (|| {
        let g = wb.groups.get(wb.active_group)?;
        if !g.body.contains(pos) {
            return None;
        }
        let v = g.active_view()?;
        if !v.geo.text.contains(pos) || v.find.hit(pos).is_some() {
            return None;
        }
        let d = wb.docs.get(v.doc)?;
        if !d.is_ready() {
            return None;
        }
        let off = v.offset_at(d, pos, &m);
        let w = d.buffer.word_range_at(off).filter(|r| r.end > r.start && r.start <= off && off < r.end);
        Some((v.doc, off, w))
    })();
    let tracked = hit.as_ref().is_some_and(|(d, _, _)| wb.lsp.0.borrow().docs.contains_key(d));
    let target = hit.as_ref().and_then(|(d, off, _)| link_target(wb, *d, *off));
    if !down {
        let grammar = hit.as_ref().is_some_and(|(d, _, _)| wb.docs.get(*d).is_some_and(|x| x.language.has_grammar()));
        let want = match (&target, &hit) {
            (Some((r, _)), Some((d, _, _))) => Some((*d, r.clone())),
            (None, Some((d, _, Some(w)))) if tracked || grammar => Some((*d, w.clone())),
            _ => None,
        };
        let mut s = wb.lsp.0.borrow_mut();
        if s.link != want {
            s.link = want.clone();
            cx.request_redraw();
        }
        drop(s);
        if want.is_some() {
            cx.set_cursor(ferrum_gfx::CursorIcon::Pointer);
            return true;
        }
        return false;
    }
    if mods.alt || mods.shift {
        return false;
    }
    let Some((doc, off, w)) = hit else { return false };
    let target = target.map(|t| t.1);
    if target.is_none() && w.is_none() {
        return false;
    }
    let word = w.and_then(|w| wb.docs.get(doc).map(|d| d.buffer.slice(w).into_owned())).unwrap_or_default();
    wb.with_active(|v, _, _| v.sels.set_single(Selection::cursor(off)));
    wb.lsp.0.borrow_mut().link = None;
    ctrl_click(wb, cx, Fallback { doc, off, word, target });
    cx.request_redraw();
    true
}

// ---------------------------------------------------------------------------- ctrl+click
//
// Ctrl+click never fails silently. A URL opens in the browser.
// With a language server that offers definitions, its answer wins; when it finds nothing
// (or there is no server: none configured, not installed, Restricted Mode) Ferrum's own
// resolver opens an import / path target, then a definition of the word in the same file
// (tree-sitter), then definitions in the folder (a bounded search on a worker: one is
// opened, several are offered in a picker), and otherwise the status bar says "No
// definition found for 'x'".

/// What a Ctrl+click asks for when no server answers.
#[derive(Clone, Debug)]
pub struct Fallback {
    pub doc: DocId,
    pub off: usize,
    pub word: String,
    pub target: Option<Target>,
}

/// The answer of a worker started by a Ctrl+click (`requests`: remote round trips made).
pub enum Found {
    /// An import / path resolved to (file, 1-based line), or not (the word's definition
    /// is searched next).
    Link(Option<(HostPath, Option<u32>)>, Fallback, usize),
    /// Definitions of the word in the folder: (path, 0-based line, 0-based UTF-16 column).
    Defs(String, Vec<(HostPath, u32, u32)>, usize),
}

pub fn ctrl_click(wb: &mut Workbench, cx: &mut Cx, fb: Fallback) {
    if let Some(Target::Url(u)) = &fb.target {
        let u = u.clone();
        open_url(wb, &u);
        return;
    }
    let tracked = wb.lsp.0.borrow().docs.contains_key(&fb.doc);
    let ready = wb.lsp.0.borrow().caps_for_doc(fb.doc).is_some();
    let defines = super::has_cap(wb, fb.doc, |c| c.definition_provider.is_some());
    if tracked && ready && defines {
        goto(wb, GotoKind::Definition);
        wb.lsp.0.borrow_mut().click_fallback = Some(fb);
        return;
    }
    let restricted = {
        let s = wb.lsp.0.borrow();
        s.restricted.contains_key(&fb.doc) || s.restricted_inside.contains_key(&fb.doc)
    };
    if restricted && !std::mem::replace(&mut wb.lsp.0.borrow_mut().told_restricted, true) {
        wb.notify(
            Level::Info,
            "Restricted Mode: language servers are off in this folder, so Go to Definition uses Ferrum's own search. Trust the folder to start them.",
        );
    }
    fallback(wb, cx, fb);
}

/// A link opens on this machine, also in a remote window (the platform's opener).
fn open_url(wb: &mut Workbench, url: &str) {
    wb.lsp.0.borrow_mut().opened_url = Some(url.to_string());
    if !wb.commands.test_mode && !crate::terminal::input::open_uri(url) {
        wb.notify(Level::Warning, &format!("Could not open {url}"));
    }
}

pub const STATUS_ID: &str = "status.lsp.message";

/// "No definition found for 'x'" in the status bar until the caret moves (never silent).
pub fn status_message(wb: &mut Workbench, text: &str) {
    wb.status.set(crate::statusbar::StatusItem::new(STATUS_ID, text).left(1).icon(crate::icons::Icon::Info));
    let at = wb.active_doc_view().map(|(d, v)| (d.id, v.sels.primary().head, d.buffer.version()));
    wb.lsp.0.borrow_mut().status_msg = Some(at);
}

fn no_definition(wb: &mut Workbench, word: &str) {
    status_message(wb, &format!("No definition found for '{word}'"));
}

/// A path as the resolver spells it (`/`-separated), local or remote.
fn probe_path(p: &HostPath) -> String {
    match p {
        HostPath::Local(p) => p.to_string_lossy().replace('\\', "/"),
        HostPath::Remote(r) => r.display().into_owned(),
    }
}

/// Where the resolver and the search look: the local disk, or the remote host through
/// `PathProbe` (`None`: a remote host that cannot answer it, an older server, or no
/// connection).
#[derive(Clone)]
enum ProbeHost {
    Local,
    Remote(ferrum_remote::conn::Connection),
}

impl ProbeHost {
    fn of(wb: &Workbench) -> Option<ProbeHost> {
        if !wb.host.is_remote() {
            return Some(ProbeHost::Local);
        }
        let c = wb.host.conn()?;
        c.server_has(ferrum_remote_proto::version::CAP_PATH_PROBE).then(|| ProbeHost::Remote(c.clone()))
    }

    /// Runs on the worker thread.
    fn probe(&self) -> Box<dyn links::Probe> {
        match self {
            ProbeHost::Local => Box::new(links::LocalProbe),
            ProbeHost::Remote(c) => Box::new(links::RemoteProbe::new(c.clone())),
        }
    }

    fn host_path(&self, s: String) -> Option<HostPath> {
        match self {
            ProbeHost::Local => Some(HostPath::Local(std::path::PathBuf::from(s))),
            ProbeHost::Remote(_) => ferrum_remote_proto::RemotePath::parse(&s).ok().map(HostPath::Remote),
        }
    }
}

fn spawn_click(wb: &Workbench, job: impl FnOnce() -> Found + Send + 'static) {
    let (tx, rx) = crossbeam_channel::bounded(1);
    let waker = wb.waker.clone();
    wb.lsp.0.borrow_mut().click_rx = Some(rx);
    let started = std::thread::Builder::new().name("ferrum-ctrl-click".into()).spawn(move || {
        let _ = tx.send(job());
        waker();
    });
    if started.is_err() {
        wb.lsp.0.borrow_mut().click_rx = None;
    }
}

/// The server found nothing (or there is none): the import / path, then definitions.
pub fn fallback(wb: &mut Workbench, _cx: &mut Cx, fb: Fallback) {
    let file = wb.docs.get(fb.doc).and_then(|d| d.host_path()).map(|p| probe_path(&p));
    let root = wb.workspace.as_ref().map(|w| probe_path(&w.root));
    if let (Some(t), Some(file), Some(host)) = (fb.target.clone(), file, ProbeHost::of(wb)) {
        let root = root.unwrap_or_else(|| links::parent(&file));
        spawn_click(wb, move || {
            let pr = host.probe();
            let r = links::resolve(pr.as_ref(), &t, &file, &root).and_then(|(f, l)| host.host_path(f).map(|p| (p, l)));
            Found::Link(r, fb, pr.requests())
        });
        return;
    }
    definition_fallback(wb, fb);
}

fn definition_fallback(wb: &mut Workbench, fb: Fallback) {
    if fb.word.is_empty() || !fb.word.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$') {
        let what = match &fb.target {
            Some(Target::Js(s)) | Some(Target::RustMod(s)) | Some(Target::Path(s, _)) => s.clone(),
            Some(Target::Py { module, .. }) => module.clone(),
            _ => fb.word.clone(),
        };
        no_definition(wb, &what);
        return;
    }
    let Some(d) = wb.docs.get(fb.doc) else { return };
    let lang = d.language;
    if d.buffer.len_bytes() <= 2 << 20 {
        let text = d.buffer.text();
        let defs = links::definitions_in(lang, &text, &fb.word, links::SEARCH_RESULTS);
        if let Some(r) = defs.iter().find(|r| !(r.start <= fb.off && fb.off <= r.end)).cloned() {
            before_jump(wb);
            wb.with_active(|v, d, m| {
                v.sels.set_single(Selection::cursor(r.start));
                v.reveal(d, m, true);
            });
            return;
        }
    }
    // the folder, on this machine or on the remote host
    let here = wb.docs.get(fb.doc).and_then(|d| d.host_path()).map(|p| probe_path(&p));
    let (Some(root), Some(host)) = (wb.workspace.as_ref().map(|w| probe_path(&w.root)), ProbeHost::of(wb)) else {
        no_definition(wb, &fb.word);
        return;
    };
    let word = fb.word.clone();
    let here_row = wb.docs.get(fb.doc).map(|d| d.buffer.row_of(fb.off));
    spawn_click(wb, move || {
        let pr = host.probe();
        let defs = links::search_definitions(pr.as_ref(), &root, lang, &word)
            .into_iter()
            .filter(|(p, l, _)| !(Some(p) == here.as_ref() && Some(*l) == here_row))
            .filter_map(|(p, l, c)| host.host_path(p).map(|p| (p, l, c)))
            .collect();
        Found::Defs(word, defs, pr.requests())
    });
}

/// A Ctrl+click worker answered (from `lsp::wake`).
pub fn drain_clicks(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let found = wb.lsp.0.borrow().click_rx.as_ref().and_then(|r| r.try_recv().ok());
    let Some(found) = found else { return false };
    wb.lsp.0.borrow_mut().click_rx = None;
    let n = match &found {
        Found::Link(_, _, n) | Found::Defs(_, _, n) => *n,
    };
    wb.lsp.0.borrow_mut().click_requests += n;
    match found {
        Found::Link(Some((path, line)), _, _) => {
            wb.open_host_file(cx, &path, OpenOptions { goto: line.map(|l| (l, 1)), ..Default::default() });
        }
        Found::Link(None, fb, _) => definition_fallback(wb, fb),
        Found::Defs(word, defs, _) => match defs.len() {
            0 => no_definition(wb, &word),
            1 => jump(wb, cx, &defs[0].0, Position::new(defs[0].1, defs[0].2)),
            n => {
                let w = word.encode_utf16().count() as u32;
                let locs: Vec<(HostPath, Range)> = defs.iter().map(|(p, l, c)| (p.clone(), Range::new(Position::new(*l, *c), Position::new(*l, *c + w)))).collect();
                let items = location_items(wb, &locs);
                open_pick(wb, &format!("{n} definitions of '{word}'"), items, |wb, cx, it| {
                    if let Some((p, pos)) = parse_item_id(&it.id) {
                        jump(wb, cx, &p, pos);
                    }
                });
            }
        },
    }
    true
}

/// "Install it in WSL with `…`": the install command of the usual server for `lang`
/// (`remote`: the host's label). A server that runs on Node.js says so.
pub fn install_hint(lang: &str, remote: Option<&str>) -> Option<String> {
    let windows = remote.is_none() && cfg!(windows);
    const NODE: &str = " (needs Node.js)";
    // gopls is built by Go itself: with Go installed, Ferrum offers to do that.
    if lang == "go" {
        let place = match remote {
            Some(h) if h.starts_with("WSL") => " in WSL".to_string(),
            Some(h) => format!(" on {h}"),
            None => String::new(),
        };
        return Some(format!("Install Go{place} (https://go.dev/dl/): Ferrum then offers to build gopls with it"));
    }
    let (cmd, note) = match lang {
        "typescript" | "javascript" | "typescriptreact" | "javascriptreact" => ("npm install -g typescript-language-server typescript", NODE),
        "python" => ("uv tool install ty", " (or `pip install ty`)"),
        "rust" => ("rustup component add rust-analyzer", ""),
        "c" | "cpp" if windows => ("winget install LLVM.LLVM", ""),
        "c" | "cpp" if cfg!(target_os = "macos") && remote.is_none() => ("brew install llvm", ""),
        "c" | "cpp" => ("sudo apt install clangd", ""),
        "json" | "jsonc" | "html" | "css" => ("npm install -g vscode-langservers-extracted", NODE),
        "yaml" => ("npm install -g yaml-language-server", NODE),
        "shellscript" => ("npm install -g bash-language-server", NODE),
        _ => return None,
    };
    let place = match remote {
        Some(h) if h.starts_with("WSL") => "in WSL".to_string(),
        Some(h) => format!("on {h}"),
        None if windows => "in PowerShell".to_string(),
        None => "in a terminal".to_string(),
    };
    Some(format!("Install it {place} with `{cmd}`{note}"))
}

#[cfg(test)]
mod tests {
    use super::install_hint;

    #[test]
    fn the_python_hint_names_ty() {
        assert_eq!(install_hint("python", Some("WSL: Ubuntu")).unwrap(), "Install it in WSL with `uv tool install ty` (or `pip install ty`)");
        assert_eq!(install_hint("python", Some("devbox")).unwrap(), "Install it on devbox with `uv tool install ty` (or `pip install ty`)");
        let here = if cfg!(windows) { "in PowerShell" } else { "in a terminal" };
        assert_eq!(install_hint("python", None).unwrap(), format!("Install it {here} with `uv tool install ty` (or `pip install ty`)"));
        assert!(!install_hint("python", None).unwrap().contains("Node"));
    }

    #[test]
    fn a_server_that_runs_on_node_says_so() {
        let node = [
            ("typescript", "typescript-language-server typescript"),
            ("javascript", "typescript-language-server typescript"),
            ("typescriptreact", "typescript-language-server typescript"),
            ("javascriptreact", "typescript-language-server typescript"),
            ("json", "vscode-langservers-extracted"),
            ("jsonc", "vscode-langservers-extracted"),
            ("html", "vscode-langservers-extracted"),
            ("css", "vscode-langservers-extracted"),
            ("yaml", "yaml-language-server"),
            ("shellscript", "bash-language-server"),
        ];
        for (lang, package) in node {
            assert_eq!(install_hint(lang, Some("WSL: Ubuntu")).unwrap(), format!("Install it in WSL with `npm install -g {package}` (needs Node.js)"), "{lang}");
            let here = if cfg!(windows) { "in PowerShell" } else { "in a terminal" };
            assert_eq!(install_hint(lang, None).unwrap(), format!("Install it {here} with `npm install -g {package}` (needs Node.js)"), "{lang}");
        }
        // Every language whose default server is one of the Node servers has such a hint.
        for l in ferrum_syntax::LanguageRegistry::builtin().languages() {
            let Some(c) = &l.lsp else { continue };
            let on_node = ["typescript-language-server", "vscode-json-language-server", "vscode-html-language-server", "vscode-css-language-server", "yaml-language-server", "bash-language-server"];
            if on_node.contains(&c.command) {
                assert!(install_hint(l.id, None).is_some_and(|h| h.ends_with("(needs Node.js)")), "{}", l.id);
            }
        }
    }

    #[test]
    fn the_other_hints_keep_their_command_and_place() {
        assert_eq!(install_hint("rust", Some("WSL: Ubuntu")).unwrap(), "Install it in WSL with `rustup component add rust-analyzer`");
        assert_eq!(install_hint("go", Some("devbox")).unwrap(), "Install Go on devbox (https://go.dev/dl/): Ferrum then offers to build gopls with it");
        assert_eq!(install_hint("go", Some("WSL: Ubuntu")).unwrap(), "Install Go in WSL (https://go.dev/dl/): Ferrum then offers to build gopls with it");
        assert_eq!(install_hint("go", None).unwrap(), "Install Go (https://go.dev/dl/): Ferrum then offers to build gopls with it");
        assert_eq!(install_hint("c", Some("devbox")).unwrap(), "Install it on devbox with `sudo apt install clangd`");
        assert_eq!(install_hint("plaintext", None), None);
    }
}

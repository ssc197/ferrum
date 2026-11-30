//! Breadcrumbs: a row between an editor group's tab strip and its
//! body with the active file's path relative to the workspace root, then, once the
//! language server has answered `textDocument/documentSymbol` for the document (Go to
//! Symbol), the chain of symbols that contains the caret. It never requests symbols on
//! its own. A click on a folder opens Quick Open on that folder; a click on the file or a
//! symbol runs Go to Symbol.

use super::Workbench;
use crate::docs::DocId;
use ferrum_gfx::{Cx, FontId, Point, Rect, Scene};
use serde_json::Value;

/// One symbol of a document's outline, with its whole range (LSP line, character).
#[derive(Clone, Debug, PartialEq)]
pub struct OutlineSymbol {
    pub name: String,
    pub depth: u32,
    pub start: (u32, u32),
    pub end: (u32, u32),
}

/// The outline from a `documentSymbol` result (hierarchical `DocumentSymbol`s; flat
/// `SymbolInformation`s use their location's range, depth 0).
pub fn outline(result: &Value) -> Vec<OutlineSymbol> {
    fn walk(v: &Value, depth: u32, out: &mut Vec<OutlineSymbol>) {
        let Some(a) = v.as_array() else { return };
        for s in a {
            let range = if s.get("range").is_some() { &s["range"] } else { &s["location"]["range"] };
            let pos = |p: &Value| (p["line"].as_u64().unwrap_or(0) as u32, p["character"].as_u64().unwrap_or(0) as u32);
            let name = s["name"].as_str().unwrap_or("").to_string();
            if !name.is_empty() && range.is_object() {
                out.push(OutlineSymbol { name, depth, start: pos(&range["start"]), end: pos(&range["end"]) });
            }
            if let Some(ch) = s.get("children") {
                walk(ch, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(result, 0, &mut out);
    out
}

/// The names of the symbols containing `pos`, outermost first.
pub fn chain(outline: &[OutlineSymbol], pos: (u32, u32)) -> Vec<String> {
    let mut out: Vec<&OutlineSymbol> = outline.iter().filter(|s| s.start <= pos && pos <= s.end).collect();
    out.sort_by_key(|s| (s.depth, std::cmp::Reverse(s.end), s.start));
    // One symbol per depth: the innermost that contains it.
    let mut chain: Vec<String> = Vec::new();
    let mut last_depth = None;
    for s in out {
        if last_depth == Some(s.depth) {
            continue;
        }
        last_depth = Some(s.depth);
        chain.push(s.name.clone());
    }
    chain
}

#[derive(Clone, Debug, PartialEq)]
pub enum SegKind {
    /// A folder, with its path relative to the workspace root.
    Folder(String),
    File,
    Symbol,
}

#[derive(Clone, Debug)]
pub struct Segment {
    pub label: String,
    pub kind: SegKind,
}

/// What the breadcrumb row of group `gi` shows (empty: no row).
pub fn segments(wb: &Workbench, gi: usize) -> Vec<Segment> {
    let Some(g) = wb.groups.get(gi) else { return Vec::new() };
    let Some(view) = g.active_view() else { return Vec::new() };
    let Some(doc) = wb.docs.get(view.doc) else { return Vec::new() };
    let mut out = Vec::new();
    let rel = match (doc.host_path(), wb.workspace.as_ref()) {
        (Some(p), Some(w)) => p.relative_to(&w.root).filter(|r| !r.is_empty()),
        _ => None,
    };
    match rel {
        Some(rel) => {
            let parts: Vec<&str> = rel.split('/').collect();
            for (i, part) in parts.iter().enumerate() {
                if i + 1 == parts.len() {
                    out.push(Segment { label: part.to_string(), kind: SegKind::File });
                } else {
                    out.push(Segment { label: part.to_string(), kind: SegKind::Folder(parts[..=i].join("/")) });
                }
            }
        }
        None => out.push(Segment { label: doc.title(), kind: SegKind::File }),
    }
    if let Some(outline) = wb.lsp.0.borrow().outlines.get(&view.doc) {
        let head = view.sels.primary().head;
        let b = &doc.buffer;
        let row = b.row_of(head);
        let col = head - b.line_start(row);
        // LSP characters are UTF-16; the byte column is close enough to pick the
        // containing symbol (ranges are whole lines in practice).
        for name in chain(outline, (row, col as u32)) {
            out.push(Segment { label: name, kind: SegKind::Symbol });
        }
    }
    out
}

/// `breadcrumbs.enabled` (VS Code's key, default true).
pub fn enabled(wb: &Workbench) -> bool {
    wb.settings.value("breadcrumbs.enabled").as_bool().unwrap_or(true)
}

/// Whether group `gi` shows a breadcrumb row (enabled, and an editor is open in it).
pub fn shown(wb: &Workbench, gi: usize) -> bool {
    enabled(wb) && wb.groups.get(gi).is_some_and(|g| g.active_view().is_some_and(|v| wb.docs.get(v.doc).is_some_and(|d| !d.is_virtual())))
}

/// Paint the row of group `gi` into `row`; records the segments' hit rects.
pub fn paint(wb: &mut Workbench, gi: usize, scene: &mut Scene, cx: &mut Cx, row: Rect) {
    let th = wb.theme.clone();
    let m = wb.m;
    let segs = segments(wb, gi);
    let fg = th.get("breadcrumb.foreground", th.text_subtle);
    let focus_fg = th.get("breadcrumb.focusForeground", th.sidebar_fg);
    let fs = m.px(12.0);
    let mut x = row.x + m.px(18.0);
    scene.push_clip(row);
    let n = segs.len();
    let mut hits = Vec::new();
    for (i, s) in segs.into_iter().enumerate() {
        if i > 0 {
            let sep = cx.text().shape("\u{203a}", FontId::UI, fs, th.icon_subtle);
            x += m.px(6.0);
            scene.draw_text_line(&sep, Point::new(x, row.y), row.h);
            x += sep.width() + m.px(6.0);
        }
        let l = cx.text().shape(&s.label, FontId::UI, fs, if i + 1 == n { focus_fg } else { fg });
        scene.draw_text_line(&l, Point::new(x, row.y), row.h);
        hits.push((Rect::new(x, row.y, l.width(), row.h), s));
        x += l.width();
        if x > row.right() {
            break;
        }
    }
    scene.pop_clip();
    wb.breadcrumbs.retain(|(g, _, _)| *g != gi);
    wb.breadcrumbs.extend(hits.into_iter().map(|(r, s)| (gi, r, s)));
}

/// A press at `pos`: runs the segment's action. True when a segment was hit.
pub fn press(wb: &mut Workbench, pos: Point, cx: &mut Cx) -> bool {
    let Some((gi, _, seg)) = wb.breadcrumbs.iter().find(|(_, r, _)| r.contains(pos)).cloned() else { return false };
    if wb.active_group != gi {
        wb.active_group = gi;
    }
    match seg.kind {
        SegKind::Folder(rel) => { wb.run_command(cx, "workbench.action.quickOpen", &Value::from(format!("{rel}/"))); }
        SegKind::File | SegKind::Symbol => { wb.run_command(cx, "workbench.action.gotoSymbol", &Value::Null); }
    }
    cx.request_redraw();
    true
}

/// dump-state `/breadcrumbs`: the active group's segments.
pub fn dump(wb: &Workbench) -> Value {
    if !shown(wb, wb.active_group) {
        return Value::Null;
    }
    Value::from(segments(wb, wb.active_group).into_iter().map(|s| s.label).collect::<Vec<_>>())
}

/// Keep the outline of `doc` from a `documentSymbol` result.
pub fn remember_outline(wb: &mut Workbench, doc: DocId, result: &Value) {
    let o = outline(result);
    wb.lsp.0.borrow_mut().outlines.insert(doc, o);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chain_follows_nested_ranges() {
        let r = |a: u32, b: u32| json!({"start": {"line": a, "character": 0}, "end": {"line": b, "character": 1}});
        let v = json!([
            { "name": "Point", "range": r(0, 3), "children": [ { "name": "x", "range": r(1, 1) } ] },
            { "name": "main", "range": r(4, 8), "children": [ { "name": "inner", "range": r(5, 6) } ] }
        ]);
        let o = outline(&v);
        assert_eq!(chain(&o, (1, 0)), ["Point", "x"]);
        assert_eq!(chain(&o, (2, 0)), ["Point"]);
        assert_eq!(chain(&o, (5, 0)), ["main", "inner"]);
        assert_eq!(chain(&o, (8, 0)), ["main"]);
        assert!(chain(&o, (9, 0)).is_empty());
    }
}

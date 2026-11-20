//! Diagnostics: storage from `publishDiagnostics`, squiggles / gutter / overview marks,
//! next / previous problem (F8 / shift+F8).

#[allow(unused_imports)]
use ferrum_lsp::Requests as _;
use super::state::{DocDiag, FileDiags, LspState};
use crate::docs::{DocId, Document};
use crate::editor::ext::{GutterDecoration, GutterLane, GutterMark, InlineDecoration, InlineStyle, OverviewMark};
use crate::icons::Icon;
use crate::theme::UiTheme;
use crate::workbench::{OpenOptions, Workbench};
use ferrum_gfx::{Color, Cx};
use ferrum_lsp::lsp_types::{Diagnostic, Uri};
use super::backend::ServerKey;
use ferrum_lsp::uri::normalize_uri_str;

/// Diagnostic colors resolved from the theme (decorations get no theme access).
#[derive(Clone, Debug)]
pub struct Colors {
    pub theme_name: String,
    pub error: Color,
    pub warning: Color,
    pub info: Color,
    pub hint: Color,
    pub editor_bg: Color,
    pub fg: Color,
    pub link: Color,
    pub lightbulb: Color,
    pub snippet_bg: Color,
    pub snippet_border: Color,
}

impl Default for Colors {
    fn default() -> Self {
        Colors {
            theme_name: String::new(),
            error: Color::rgb(0xf14c4c),
            warning: Color::rgb(0xcca700),
            info: Color::rgb(0x3794ff),
            hint: Color::rgba(0xeeeeeeb3),
            editor_bg: Color::rgb(0x1e1e1e),
            fg: Color::rgb(0xd4d4d4),
            link: Color::rgb(0x4e94ce),
            lightbulb: Color::rgb(0xffcc00),
            snippet_bg: Color::rgba(0x7c7c7c4d),
            snippet_border: Color::rgba(0x00000000),
        }
    }
}

impl Colors {
    pub fn from_theme(t: &UiTheme) -> Colors {
        let d = Colors::default();
        let light = !t.dark;
        Colors {
            theme_name: t.name.clone(),
            error: t.get("editorError.foreground", if light { Color::rgb(0xe51400) } else { d.error }),
            warning: t.get("editorWarning.foreground", if light { Color::rgb(0xbf8803) } else { d.warning }),
            info: t.get("editorInfo.foreground", if light { Color::rgb(0x1a85ff) } else { d.info }),
            hint: t.get("editorHint.foreground", if light { Color::rgb(0x6c6c6c) } else { d.hint }),
            editor_bg: t.editor_bg,
            fg: t.editor_fg,
            link: t.get("editorLink.activeForeground", if light { Color::rgb(0x0000ff) } else { d.link }),
            lightbulb: t.get("editorLightBulb.foreground", if light { Color::rgb(0xddb100) } else { d.lightbulb }),
            snippet_bg: t.get("editor.snippetTabstopHighlightBackground", d.snippet_bg),
            snippet_border: t.get("editor.snippetTabstopHighlightBorder", d.snippet_border),
        }
    }

    pub fn severity(&self, sev: u8) -> Color {
        match sev {
            1 => self.error,
            2 => self.warning,
            3 => self.info,
            _ => self.hint,
        }
    }
}

/// `textDocument/publishDiagnostics`.
/// Store a server's diagnostics for `uri`. Returns true when they differ from what was
/// stored (an identical republish changes nothing visible and must not repaint).
pub fn publish(wb: &mut Workbench, uri: &Uri, items: Vec<Diagnostic>, server: Option<ServerKey>) -> bool {
    let rc = super::rc(wb);
    let mut s = rc.borrow_mut();
    let norm = normalize_uri_str(uri.as_str());
    let same = match s.files.get(&norm) {
        Some(f) => f.items == items,
        None => items.is_empty(),
    };
    if same {
        return false;
    }
    if items.is_empty() {
        s.files.remove(&norm);
    } else {
        s.files.insert(norm.clone(), FileDiags { uri: uri.clone(), path: super::backend::host_path_of(uri, wb.host.is_remote()), items: items.clone(), server });
    }
    if let Some(id) = s.doc_by_norm(&norm)
        && let Some(d) = wb.docs.get(id)
    {
        let diags: Vec<DocDiag> = items.iter().map(|x| DocDiag::from_lsp(x, &d.buffer)).collect();
        if let Some(t) = s.docs.get_mut(&id) {
            t.diags = diags;
        }
    }
    s.problems_version += 1;
    true
}

/// Byte range a squiggle covers (empty ranges get the word / one char).
fn visible_range(doc: &Document, r: &std::ops::Range<usize>) -> std::ops::Range<usize> {
    if r.start < r.end {
        return r.clone();
    }
    let b = &doc.buffer;
    if let Some(w) = b.word_range_at(r.start)
        && w.end > w.start
    {
        return w;
    }
    let end = b.clip_offset_forward((r.start + 1).min(b.line_end(b.row_of(r.start))));
    if end > r.start {
        r.start..end
    } else {
        r.start.saturating_sub(1)..r.start
    }
}

pub fn inline(s: &LspState, doc: &Document, range: std::ops::Range<usize>, out: &mut Vec<InlineDecoration>) {
    if let Some(t) = s.docs.get(&doc.id) {
        // Draw lower severities first so errors end up on top.
        for sev in [4u8, 3, 2, 1] {
            for d in t.diags.iter().filter(|d| d.severity == sev) {
                let r = visible_range(doc, &d.range);
                if r.end < range.start || r.start > range.end {
                    continue;
                }
                let c = s.colors.severity(d.severity);
                if d.unnecessary {
                    out.push(InlineDecoration { range: r.clone(), style: InlineStyle::Faded(s.colors.editor_bg.with_alpha(0.45)) });
                }
                if d.deprecated {
                    out.push(InlineDecoration { range: r.clone(), style: InlineStyle::Strikethrough(s.colors.fg.with_alpha(0.8)) });
                }
                if (d.unnecessary || d.deprecated) && d.severity >= 3 {
                    continue;
                }
                let style = if d.severity == 4 { InlineStyle::Underline(c.with_alpha(0.6)) } else { InlineStyle::Squiggle(c) };
                let r = if d.severity == 4 { r.start..(r.start + 3).min(r.end.max(r.start + 1)) } else { r };
                let r = r.start..doc.buffer.clip_offset(r.end);
                out.push(InlineDecoration { range: r, style });
            }
        }
    }
    super::snippet::inline(s, doc, &range, out);
    if let Some((d, r)) = &s.link
        && *d == doc.id
    {
        out.push(InlineDecoration { range: r.clone(), style: InlineStyle::Underline(s.colors.link) });
    }
}

pub fn gutter(s: &LspState, doc: &Document, rows: std::ops::Range<u32>, out: &mut Vec<GutterDecoration>) {
    let bulb = s.lightbulb.filter(|(d, _, _)| *d == doc.id).map(|(_, r, _)| r);
    if let Some(r) = bulb
        && rows.contains(&r)
    {
        out.push(GutterDecoration { row: r, lane: GutterLane::Glyph, mark: GutterMark::Icon(Icon::Lightbulb, s.colors.lightbulb) });
    }
    let Some(t) = s.docs.get(&doc.id) else { return };
    let mut best: std::collections::BTreeMap<u32, u8> = Default::default();
    for d in &t.diags {
        if d.severity > 2 {
            continue;
        }
        let row = doc.buffer.row_of(d.range.start);
        if !rows.contains(&row) || Some(row) == bulb {
            continue;
        }
        let e = best.entry(row).or_insert(d.severity);
        *e = (*e).min(d.severity);
    }
    for (row, sev) in best {
        let icon = if sev == 1 { Icon::Error } else { Icon::Warning };
        out.push(GutterDecoration { row, lane: GutterLane::Glyph, mark: GutterMark::Icon(icon, s.colors.severity(sev)) });
    }
}

pub fn overview(s: &LspState, doc: &Document, out: &mut Vec<OverviewMark>) {
    let Some(t) = s.docs.get(&doc.id) else { return };
    for sev in [3u8, 2, 1] {
        for d in t.diags.iter().filter(|d| d.severity == sev) {
            out.push(OverviewMark { row: doc.buffer.row_of(d.range.start), color: s.colors.severity(d.severity) });
        }
    }
}

/// Diagnostics of `doc` touching `off`.
pub fn at_offset(s: &LspState, doc: DocId, off: usize) -> Vec<DocDiag> {
    let Some(t) = s.docs.get(&doc) else { return Vec::new() };
    let mut v: Vec<DocDiag> = t
        .diags
        .iter()
        .filter(|d| d.range.start <= off && off <= d.range.end.max(d.range.start + 1))
        .cloned()
        .collect();
    v.sort_by_key(|d| d.severity);
    v
}

/// F8 / shift+F8: move to the next / previous problem (wrapping across files like
/// `editor.action.marker.nextInFiles`) and show its message.
pub fn goto_next(wb: &mut Workbench, cx: &mut Cx, forward: bool) {
    let rc = super::rc(wb);
    // Problems of the active file (ordered by position).
    let active = wb.active_doc_view().map(|(d, v)| (d.id, v.sels.primary().head, d.host_path()));
    type Target = (Option<DocId>, crate::host::HostPath, usize, (u32, u32));
    let target: Option<Target> = {
        let s = rc.borrow();
        let mut in_file: Vec<(usize, u8)> = Vec::new();
        if let Some((id, _, _)) = &active
            && let Some(t) = s.docs.get(id)
        {
            in_file = t.diags.iter().filter(|d| d.severity < 4).map(|d| (d.range.start, d.severity)).collect();
            in_file.sort();
            in_file.dedup_by_key(|x| x.0);
        }
        let head = active.as_ref().map(|a| a.1).unwrap_or(0);
        let next = if forward {
            in_file.iter().find(|(o, _)| *o > head).copied()
        } else {
            in_file.iter().rev().find(|(o, _)| *o < head).copied()
        };
        match (next, &active) {
            (Some((off, _)), Some((id, _, Some(p)))) => Some((Some(*id), p.clone(), off, (0, 0))),
            _ => {
                // Next file with problems (sorted by path), wrapping to this file.
                let mut files: Vec<(crate::host::HostPath, Vec<(u32, u32)>)> = s
                    .files
                    .values()
                    .filter_map(|f| {
                        let mut pos: Vec<(u32, u32)> =
                            f.items.iter().filter(|d| super::state::severity_of(d) < 4).map(|d| (d.range.start.line, d.range.start.character)).collect();
                        pos.sort();
                        f.path.clone().map(|p| (p, pos))
                    })
                    .filter(|(_, v)| !v.is_empty())
                    .collect();
                files.sort_by(|a, b| a.0.cmp(&b.0));
                if files.is_empty() {
                    None
                } else {
                    let cur = active.as_ref().and_then(|a| a.2.clone());
                    let i = match &cur {
                        Some(c) => {
                            let pos = files.iter().position(|(p, _)| p == c);
                            match (pos, forward) {
                                (Some(i), true) => (i + 1) % files.len(),
                                (Some(i), false) => (i + files.len() - 1) % files.len(),
                                (None, true) => files.iter().position(|(p, _)| p > c).unwrap_or(0),
                                (None, false) => files.iter().rposition(|(p, _)| p < c).unwrap_or(files.len() - 1),
                            }
                        }
                        None => 0,
                    };
                    let (p, v) = &files[i];
                    let pos = if forward { v[0] } else { v[v.len() - 1] };
                    Some((None, p.clone(), usize::MAX, pos))
                }
            }
        }
    };
    let Some((doc, path, off, lsp)) = target else {
        wb.notify(crate::notify::Level::Info, "No problems have been detected in the workspace.");
        return;
    };
    match doc {
        Some(id) if off != usize::MAX => {
            super::nav::before_jump(wb);
            wb.with_active(|v, d, m| {
                v.sels.set_single(ferrum_text::Selection::cursor(off));
                v.reveal(d, m, true);
            });
            super::hover::show_diagnostics_at(wb, cx, id, off);
        }
        _ => {
            wb.open_host_file(cx, &path, OpenOptions { goto: Some((lsp.0 + 1, lsp.1 + 1)), ..Default::default() });
            super::hover::show_diagnostics_when_ready(wb, path, lsp);
        }
    }
}

//! Clicking web addresses and file paths in the conversation's Markdown text.
//!
//! The layout (`lsp::markdown`) finds the targets of each block (links with an allowed
//! address, code spans and words that are an address or a path); this module records where the
//! visible ones were painted (like the selection's lines), tells the pointer what is under it,
//! underlines the hovered one, and acts on a click:
//!
//! * a web address opens in the system browser (`terminal::input::open_link`; a scripted run
//!   records it instead);
//! * a path opens in Ferrum through `open_file::open_clicked`: the same checks as the agents'
//!   `open_file` tool, the user's focus, a toast when refused.
//!
//! A press on a target still starts a text selection; only a release without movement on the
//! same target acts. Nothing here touches the file system and nothing is timed: the hover
//! changes with the pointer's moves, and only a change repaints. No address or path is logged.

use ferrum_gfx::{Color, Cx, Point, Rect, Scene};
use serde_json::{Value, json};

use super::select::RowKey;
use super::ChatView;
use crate::agent::chat_layout::MdLayout;
use crate::lsp::markdown::TargetKind;
use crate::workbench::Workbench;

/// A target by identity: its row, the block of the row's layout and its place in the block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LinkKey {
    row: RowKey,
    block: usize,
    idx: usize,
}

/// A visible target as painted.
pub(super) struct LinkHit {
    key: LinkKey,
    kind: TargetKind,
    text: String,
    dest: String,
    line: Option<u32>,
    col: Option<u32>,
    color: Color,
    /// Where each part is, and the y of its underline.
    parts: Vec<(Rect, f32)>,
}

#[derive(Default)]
pub(super) struct Links {
    hits: Vec<LinkHit>,
    pub hover: Option<LinkKey>,
    /// The target a press began on (it acts on the release when nothing moved).
    pub down: Option<LinkKey>,
}

impl Links {
    pub fn clear(&mut self) {
        self.hits.clear();
    }

    /// Record the visible targets of a painted Markdown row (`x`, `y`: where its first block
    /// starts, as `paint_md` places them).
    #[allow(clippy::too_many_arguments)]
    pub fn collect(&mut self, key: RowKey, parts: &MdLayout, x: f32, y: f32, gap: f32, pad: f32, clip: Rect) {
        let mut by = y;
        for (bi, (l, code)) in parts.blocks().enumerate() {
            let (ox, oy, bh) = if *code { (x + pad, by + pad, l.height + pad * 2.0) } else { (x, by, l.height) };
            if !l.targets.is_empty() && by + bh >= clip.y && by <= clip.bottom() {
                for (idx, t) in l.targets.iter().enumerate() {
                    let parts: Vec<(Rect, f32)> = t
                        .rects(l)
                        .map(|(r, ul)| (Rect::new(ox + r.x, oy + r.y, r.w, r.h), oy + ul))
                        .filter(|(r, _)| r.bottom() >= clip.y && r.y <= clip.bottom())
                        .collect();
                    if !parts.is_empty() {
                        self.hits.push(LinkHit {
                            key: LinkKey { row: key, block: bi, idx },
                            kind: t.kind,
                            text: t.text.clone(),
                            dest: t.dest.clone(),
                            line: t.line,
                            col: t.col,
                            color: t.color,
                            parts,
                        });
                    }
                }
            }
            by += bh + gap;
        }
    }

    fn hit_at(&self, p: Point) -> Option<(&LinkHit, Rect)> {
        self.hits.iter().find_map(|h| h.parts.iter().find(|(r, _)| r.contains(p)).map(|(r, _)| (h, *r)))
    }

    pub fn key_at(&self, p: Point) -> Option<LinkKey> {
        self.hit_at(p).map(|(h, _)| h.key)
    }

    /// The tooltip of the target under `p`: its part's rectangle and the text.
    pub fn tip_at(&self, p: Point) -> Option<(Rect, &'static str)> {
        let (h, r) = self.hit_at(p)?;
        Some((r, match h.kind {
            TargetKind::Url => "Open in browser",
            TargetKind::File => "Open in Ferrum",
        }))
    }

    /// The web addresses and links of the row underlined; the hovered target's line is stronger.
    pub fn paint_hover(&self, scene: &mut Scene, wb: &Workbench, row: RowKey, clip: Rect) {
        let thin = wb.m.px(1.0).max(1.0);
        scene.push_clip(clip);
        for h in self.hits.iter().filter(|h| h.key.row == row) {
            let hovered = self.hover == Some(h.key);
            // (a path in plain text or code has its line under the pointer only)
            let link = h.kind == TargetKind::Url || h.color == wb.theme.link_fg;
            let (t, color) = match (hovered, link) {
                (true, true) => (thin * 2.0, wb.theme.get("textLink.activeForeground", wb.theme.link_fg)),
                (true, false) => (thin, h.color),
                (false, true) => (thin, h.color),
                (false, false) => continue,
            };
            for (r, ul) in &h.parts {
                scene.fill_rect(Rect::new(r.x, *ul, r.w, t), color);
            }
        }
        scene.pop_clip();
    }

    /// dump-state: the targets of the last paint and the hovered one.
    pub fn dump(&self) -> Value {
        let item = |h: &LinkHit| {
            json!({
                "kind": match h.kind { TargetKind::Url => "url", TargetKind::File => "file" },
                "text": h.text,
                "dest": h.dest,
                "line": h.line,
                "color": h.color.to_hex(),
                "rects": h.parts.iter().map(|(r, _)| json!([r.x, r.y, r.w, r.h])).collect::<Vec<_>>(),
            })
        };
        json!({
            "links": self.hits.iter().map(item).collect::<Vec<_>>(),
            "linkHover": self.hover.and_then(|k| self.hits.iter().find(|h| h.key == k)).map(item),
        })
    }
}

impl ChatView {
    /// The pointer moved: the target under it (none while a drag selects, over a popup or
    /// outside the transcript) is the hovered one; only a change repaints.
    pub(super) fn link_hover_at(&mut self, wb: &mut Workbench, cx: &mut Cx, pos: Point) {
        let over = self.sel_press.is_none() && self.transcript_rect.contains(pos) && !self.under_popup(pos);
        let k = if over { self.links.key_at(pos) } else { None };
        // the window's pointer shape for this move (it resets it before each move)
        wb.agent.open_file.link_hover = k.is_some();
        if k != self.links.hover {
            self.links.hover = k;
            cx.request_redraw();
        }
    }

    /// A press on text: remember the target under it when a plain click may follow.
    pub(super) fn link_down(&mut self, pos: Point, clicks: u32, shift: bool, text_down: bool) {
        self.links.down = if text_down && clicks == 1 && !shift { self.links.key_at(pos) } else { None };
    }

    /// The release of a press that did not move: acts when it is on the target the press began
    /// on. True when it did.
    pub(super) fn link_up(&mut self, wb: &mut Workbench, cx: &mut Cx, pos: Point) -> bool {
        let Some(k) = self.links.down.take() else { return false };
        if self.links.key_at(pos) != Some(k) {
            return false;
        }
        let Some(h) = self.links.hits.iter().find(|h| h.key == k) else { return false };
        let (kind, dest, line, col) = (h.kind, h.dest.clone(), h.line, h.col);
        match kind {
            TargetKind::Url => {
                let s = &mut wb.agent.open_file;
                s.clicked_urls.push(dest.clone());
                if s.clicked_urls.len() > 16 {
                    s.clicked_urls.remove(0);
                }
                // a scripted run records the click and starts no browser
                if !wb.headless && !wb.commands.test_mode && !crate::terminal::input::open_link(&dest) {
                    wb.notify(crate::notify::Level::Warning, "The link could not be opened");
                }
            }
            TargetKind::File => crate::agent::open_file::open_clicked(wb, cx, &dest, line, col),
        }
        cx.request_redraw();
        true
    }
}

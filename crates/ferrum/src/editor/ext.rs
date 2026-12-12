//! Editor extension seam: per-line gutter decorations, inline range decorations,
//! overview-ruler marks, the wake hook and overlay widgets
//! anchored at a buffer position. LSP (diagnostics, completion, hover) and git
//! (gutter) plug in here without touching the editor's paint loop.
//!
//! Register with `wb.add_extension(Box::new(MyExt))`; show an overlay with
//! `wb.show_overlay(Box::new(MyOverlay))`.

use crate::docs::{DocId, Document};
use crate::icons::Icon;
use crate::keymap::ContextKeys;
use crate::theme::UiTheme;
use crate::workbench::{Metrics, Workbench};
use ferrum_gfx::{Color, Cx, Event, Rect, Scene, Size};
use std::ops::Range;

/// Which gutter lane a decoration goes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GutterLane {
    /// Left of the line numbers (breakpoints, diagnostics glyphs).
    Glyph,
    /// Between the line numbers and the text (git change bars).
    Change,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GutterMark {
    /// A thin full-height bar (git added / modified).
    Bar(Color),
    /// A small triangle at the top of the line (git deleted).
    DeletedMarker(Color),
    Dot(Color),
    Icon(Icon, Color),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GutterDecoration {
    pub row: u32,
    pub lane: GutterLane,
    pub mark: GutterMark,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InlineStyle {
    /// Wavy underline (diagnostics).
    Squiggle(Color),
    Underline(Color),
    Background(Color),
    Border(Color),
    /// Translucent wash drawn over the glyphs (fades text: LSP `unnecessary` tag).
    Faded(Color),
    /// Line through the text (LSP `deprecated` tag).
    Strikethrough(Color),
}

#[derive(Clone, Debug, PartialEq)]
pub struct InlineDecoration {
    /// Byte range in the document.
    pub range: Range<usize>,
    pub style: InlineStyle,
}

/// A whole-line decoration: a full-width tint,
/// a bar at the text area's left edge and, on the first line, an optional tag after the
/// text (right-aligned in the text area when the line is too long for it).
#[derive(Clone, Debug, PartialEq)]
pub struct LineDecoration {
    pub row: u32,
    pub background: Color,
    /// The 2 px bar at the text area's left edge.
    pub bar: Color,
    pub tag: Option<LineTag>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LineTag {
    pub text: String,
    pub fg: Color,
    pub bg: Color,
}

/// A mark in the vertical scrollbar's overview ruler.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverviewMark {
    pub row: u32,
    pub color: Color,
}

/// Hooks an extension can implement. All methods have empty defaults.
///
/// Document lifecycle (open / change / save / close / rename / delete) is *not* here:
/// subscribe to the document event bus instead (`wb.subscribe(Rc<dyn DocSubscriber>)`,
/// see `docs::bus`), which delivers every event no matter who holds `wb.extensions`.
pub trait EditorExtension {
    fn id(&self) -> &'static str;
    /// Gutter decorations for the visible `rows`.
    fn gutter(&self, _doc: &Document, _rows: Range<u32>, _out: &mut Vec<GutterDecoration>) {}
    /// Inline decorations intersecting the visible byte `range`.
    fn inline(&self, _doc: &Document, _range: Range<usize>, _out: &mut Vec<InlineDecoration>) {}
    /// Whole-line decorations for the visible `rows`.
    fn lines(&self, _doc: &Document, _rows: Range<u32>, _out: &mut Vec<LineDecoration>) {}
    /// Overview ruler marks for the whole document (keep it cheap; it's per frame).
    fn overview(&self, _doc: &Document, _out: &mut Vec<OverviewMark>) {}
    /// Called on every UI wake (poll your background channels here).
    /// Return true when something visible changed (a wake that reports false repaints nothing).
    fn on_wake(&mut self, _wb: &mut Workbench, _cx: &mut Cx) -> bool {
        false
    }
    /// Extra `when` context keys.
    fn context_keys(&self, _keys: &mut ContextKeys) {}
}

/// A floating widget anchored at a buffer position of the active editor
/// (completion list, hover). Gets keys before the editor while it is open.
pub trait EditorOverlay {
    fn doc(&self) -> DocId;
    /// Byte offset the widget is anchored to (shown below that line, or above).
    fn anchor(&self) -> usize;
    fn prefer_above(&self) -> bool {
        false
    }
    fn size(&self, cx: &mut Cx, theme: &UiTheme, m: &Metrics) -> Size;
    fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, rect: Rect, theme: &UiTheme, m: &Metrics);
    /// Return true if the event was consumed.
    fn event(&mut self, _wb: &mut Workbench, _ev: &Event, _cx: &mut Cx, _rect: Rect) -> bool {
        false
    }
    /// Return true once the overlay should be removed.
    fn is_closed(&self) -> bool {
        false
    }
    fn context_keys(&self, _keys: &mut ContextKeys) {}
}

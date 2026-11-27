//! Minimap (not built yet: takes no space).

use super::EditorView;
use super::paint::PaintInput;
use crate::docs::Document;
use crate::workbench::{EditorSettings, Metrics};
use ferrum_gfx::{Cx, Scene};

/// Width the minimap takes from an editor whose text area could be `avail` px wide.
pub fn width(_settings: &EditorSettings, _doc: &Document, _avail: f32, _adv: f32, _m: &Metrics) -> f32 {
    0.0
}

pub fn paint(_view: &mut EditorView, _doc: &Document, _scene: &mut Scene, _inp: &PaintInput<'_>, _cx: &mut Cx) {}

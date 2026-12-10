//! Editor panes: tabs that are not text editors: the Settings editor).
//!
//! A pane lives in an editor group's tab (`tabs::TabContent::Pane`) and is taken out of it
//! while it runs ([`with_pane`]) so it can receive `&mut Workbench`, as side-bar views are.
//! It is never dirty, never preview, and is not restored by the crash-recovery journal.

use super::Workbench;
use crate::keymap::ContextKeys;
use ferrum_gfx::{Cx, Event, Rect, Scene};
use std::any::Any;

pub trait EditorPane {
    /// Stable id of the kind: `"settings"`.
    fn id(&self) -> &'static str;
    /// The tab's title: `"Settings"`.
    fn title(&self) -> String;
    /// Paint into `rect` (the group's body, below the tab strip).
    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool);
    /// Input while the pane is the active tab of the focused group (keys after the
    /// keybindings, mouse events inside `rect`). True if used.
    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool;
    /// `when` context keys while it is the active tab (`focused`: its group has focus).
    fn context_keys(&self, focused: bool, keys: &mut ContextKeys);
    /// State for `dump-state`.
    fn dump_state(&self) -> serde_json::Value;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    /// The tooltip of the pane's own icon-only buttons under `pos` (icon tooltips).
    fn tooltip_at(&mut self, _wb: &Workbench, _pos: ferrum_gfx::Point) -> Option<crate::tooltip::Target> {
        None
    }
    /// Called after every UI wake. True to redraw.
    fn on_wake(&mut self, _wb: &mut Workbench, _cx: &mut Cx) -> bool {
        false
    }
}

/// Run `f` with the pane of tab `ti` in group `gi` taken out of the workbench. `None` if
/// that tab is not a pane (or is running already).
pub fn with_pane<R>(wb: &mut Workbench, gi: usize, ti: usize, f: impl FnOnce(&mut dyn EditorPane, &mut Workbench) -> R) -> Option<R> {
    let mut p = wb.groups.get_mut(gi)?.tabs.get_mut(ti)?.take_pane()?;
    let r = f(p.as_mut(), wb);
    // The tab may have moved while the pane ran; put it back where its id is.
    let id = p.id();
    let slot = wb
        .groups
        .iter_mut()
        .flat_map(|g| g.tabs.iter_mut())
        .find(|t| t.is_empty_pane_slot() && t.pane_kind() == Some(id));
    if let Some(t) = slot {
        t.put_pane(p);
    }
    Some(r)
}

/// Run `f` with the first pane of kind `id` (and its place), downcast to `T`.
pub fn with_pane_of<T: 'static, R>(wb: &mut Workbench, id: &str, f: impl FnOnce(&mut T, &mut Workbench) -> R) -> Option<R> {
    let (gi, ti) = find_pane(wb, id)?;
    with_pane(wb, gi, ti, |p, wb| p.as_any_mut().downcast_mut::<T>().map(|t| f(t, wb))).flatten()
}

/// (group, tab) of the first pane of kind `id`.
pub fn find_pane(wb: &Workbench, id: &str) -> Option<(usize, usize)> {
    wb.groups.iter().enumerate().find_map(|(gi, g)| g.tabs.iter().position(|t| t.pane_kind() == Some(id)).map(|ti| (gi, ti)))
}

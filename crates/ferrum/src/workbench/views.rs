//! Sidebar and panel view seams.
//!
//! Add a sidebar view (e.g. Search): implement [`SidebarView`] in a new file and call
//! `wb.register_sidebar_view(Box::new(MyView::new()))` from `Workbench::register_builtin_views`.
//! Panel tabs (Terminal, Problems, Output) implement [`PanelView`] and register with
//! `wb.register_panel_view(...)`.

use super::Workbench;
use crate::icons::Icon;
use crate::keymap::ContextKeys;
use ferrum_gfx::{Cx, Event, Rect, Scene};
use std::any::Any;

/// A view shown in the side bar, selected from the activity bar.
pub trait SidebarView {
    /// Stable id, e.g. `workbench.view.explorer`.
    fn id(&self) -> &'static str;
    /// Title shown in the side bar header (upper-cased by the container).
    fn title(&self) -> String;
    /// Activity bar icon.
    fn icon(&self) -> Icon;
    /// Optional badge count on the activity bar icon.
    fn badge(&self) -> Option<u32> {
        None
    }
    /// Paint the view's content into `rect` (below the container's title row).
    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool);
    /// Input routed to this view (mouse events inside its rect, keys while focused,
    /// after keybindings had a chance). Return true if consumed.
    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool;
    /// Called when the view gains or loses keyboard focus.
    fn on_focus(&mut self, _wb: &mut Workbench, _focused: bool) {}
    /// Contribute `when` context keys (e.g. `listFocus`) while focused.
    fn context_keys(&self, _focused: bool, _keys: &mut ContextKeys) {}
    /// Context keys that hold whether or not this view is the one on screen
    /// (e.g. `hasSearchResult`).
    fn global_context_keys(&self, _keys: &mut ContextKeys) {}
    /// Called after every UI wake (poll background services here). Return true to redraw.
    fn on_wake(&mut self, _wb: &mut Workbench, _cx: &mut Cx) -> bool {
        false
    }
    /// Title-bar action buttons: (icon, command id, tooltip).
    fn actions(&self) -> Vec<(Icon, &'static str, &'static str)> {
        Vec::new()
    }
    /// The tooltip of the item of this view under `pos` (a title button, a row): the
    /// item's rect and its text. Called while the pointer rests; must not paint.
    fn tooltip_at(&mut self, _wb: &Workbench, _pos: ferrum_gfx::Point) -> Option<crate::tooltip::Target> {
        None
    }
    /// State for `dump-state` in scripted mode.
    fn dump_state(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// A tab in the bottom panel.
pub trait PanelView {
    /// Stable id, e.g. `workbench.panel.output`, `terminal`.
    fn id(&self) -> &'static str;
    /// Tab title, e.g. `OUTPUT`.
    fn title(&self) -> String;
    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool);
    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool;
    fn on_focus(&mut self, _wb: &mut Workbench, _focused: bool) {}
    fn context_keys(&self, _focused: bool, _keys: &mut ContextKeys) {}
    fn on_wake(&mut self, _wb: &mut Workbench, _cx: &mut Cx) -> bool {
        false
    }
    /// The tooltip of the panel view's own icon-only buttons under `pos` (icon tooltips).
    fn tooltip_at(&mut self, _wb: &Workbench, _pos: ferrum_gfx::Point) -> Option<crate::tooltip::Target> {
        None
    }
    fn dump_state(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

/// Holds registered views. A view is temporarily taken out (`None`) while it runs so it
/// can receive `&mut Workbench`.
pub struct ViewHost<V: ?Sized> {
    pub views: Vec<Option<Box<V>>>,
    pub ids: Vec<&'static str>,
    pub active: usize,
    pub visible: bool,
    /// Width (side bar) or height (panel) in logical px at zoom 1.
    pub size: f32,
}

impl<V: ?Sized> ViewHost<V> {
    pub fn new(size: f32, visible: bool) -> Self {
        ViewHost {
            views: Vec::new(),
            ids: Vec::new(),
            active: 0,
            visible,
            size,
        }
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.ids.iter().position(|v| *v == id)
    }

    pub fn active_id(&self) -> Option<&'static str> {
        self.ids.get(self.active).copied()
    }

    pub fn take(&mut self, i: usize) -> Option<Box<V>> {
        self.views.get_mut(i).and_then(Option::take)
    }

    pub fn put(&mut self, i: usize, v: Box<V>) {
        if let Some(slot) = self.views.get_mut(i) {
            *slot = Some(v);
        }
    }
}

/// Run `f` with sidebar view `i` taken out of the workbench.
pub fn with_sidebar<R>(
    wb: &mut Workbench,
    i: usize,
    f: impl FnOnce(&mut dyn SidebarView, &mut Workbench) -> R,
) -> Option<R> {
    let mut v = wb.sidebar.take(i)?;
    let r = f(v.as_mut(), wb);
    wb.sidebar.put(i, v);
    Some(r)
}

/// Run `f` with Secondary Side Bar view `i` taken out of the workbench.
pub fn with_aux<R>(wb: &mut Workbench, i: usize, f: impl FnOnce(&mut dyn SidebarView, &mut Workbench) -> R) -> Option<R> {
    let mut v = wb.aux.take(i)?;
    let r = f(v.as_mut(), wb);
    wb.aux.put(i, v);
    Some(r)
}

/// Run `f` on the Secondary Side Bar view of concrete type `T`.
pub fn with_aux_of<T: 'static, R>(wb: &mut Workbench, id: &str, f: impl FnOnce(&mut T, &mut Workbench) -> R) -> Option<R> {
    let i = wb.aux.index_of(id)?;
    let Some(mut v) = wb.aux.take(i) else {
        log::debug!("aux view {id} is taken out of the workbench: the call is dropped");
        return None;
    };
    let r = v.as_any_mut().downcast_mut::<T>().map(|t| f(t, wb));
    wb.aux.put(i, v);
    r
}

/// Run `f` with panel view `i` taken out of the workbench.
pub fn with_panel<R>(
    wb: &mut Workbench,
    i: usize,
    f: impl FnOnce(&mut dyn PanelView, &mut Workbench) -> R,
) -> Option<R> {
    let mut v = wb.panel.take(i)?;
    let r = f(v.as_mut(), wb);
    wb.panel.put(i, v);
    Some(r)
}

/// Run `f` on the panel view of concrete type `T`.
pub fn with_panel_of<T: 'static, R>(wb: &mut Workbench, id: &str, f: impl FnOnce(&mut T, &mut Workbench) -> R) -> Option<R> {
    let i = wb.panel.index_of(id)?;
    let mut v = wb.panel.take(i)?;
    let r = v.as_any_mut().downcast_mut::<T>().map(|t| f(t, wb));
    wb.panel.put(i, v);
    r
}

/// Run `f` on the sidebar view of concrete type `T` (e.g. the Explorer from a command).
pub fn with_sidebar_of<T: 'static, R>(
    wb: &mut Workbench,
    id: &str,
    f: impl FnOnce(&mut T, &mut Workbench) -> R,
) -> Option<R> {
    let i = wb.sidebar.index_of(id)?;
    let Some(mut v) = wb.sidebar.take(i) else {
        // a command run from inside this view's own event finds its slot empty
        log::debug!("sidebar view {id} is taken out of the workbench: the call is dropped");
        return None;
    };
    let r = v.as_any_mut().downcast_mut::<T>().map(|t| f(t, wb));
    wb.sidebar.put(i, v);
    r
}

/// Supplies per-file decorations in the explorer (git status colors / badges).
pub trait FileDecorationProvider {
    fn decoration(&self, path: &crate::host::HostPath) -> Option<FileDecoration>;
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileDecoration {
    pub color: Option<ferrum_gfx::Color>,
    /// Short badge text shown at the right of the row (e.g. `M`, `U`, `2`).
    pub badge: Option<String>,
    /// Dim the entry (ignored files).
    pub faded: bool,
}

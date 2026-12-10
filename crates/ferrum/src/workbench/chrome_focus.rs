//! Keyboard focus for the chrome that has no `Focus` of its own: the title bar (menus,
//! command centre, Share, Chat, layout controls), the activity bar and the status bar.
//! `workbench.action.focusNextPart` / `focusPreviousPart` (F6 /
//! Shift+F6, VS Code's) walk title bar → activity bar → side bar → editor → panel →
//! secondary side bar → status bar; inside the title and status bars Left / Right move,
//! in the activity bar Up / Down; Enter or Space does what a click does; Escape returns to
//! the editor. The focus ring is drawn only for this keyboard focus, and a mouse press
//! anywhere clears it. Nothing here arms a timer or wakes the loop.

use super::{ChromeFocus, ChromePart, Focus, Hit, Workbench};
use ferrum_gfx::{Cx, Event, Key, Modifiers, MouseButton, Point, Rect, Scene};
use serde_json::{Value, json};

/// One focusable item of a part: its rect, its dump-state id and its control radius.
pub struct Item {
    pub rect: Rect,
    pub id: String,
    pub radius: f32,
    /// The landing item when F6 enters the part.
    pub home: bool,
}

/// The items of `part` as last painted, in keyboard order.
pub fn items(wb: &Workbench, part: ChromePart) -> Vec<Item> {
    let m = wb.m;
    let mut out: Vec<Item> = Vec::new();
    match part {
        ChromePart::TitleBar => {
            let t = wb.layout.titlebar;
            let mut hits: Vec<(Rect, Hit)> = wb
                .hits
                .entries()
                .iter()
                .filter(|(r, h)| {
                    t.contains(Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5))
                        && (matches!(h, Hit::MenuTitle(_) | Hit::CommandCenter | Hit::TitleShare | Hit::TitleAvatars | Hit::TitleChat | Hit::TitleAgentMode | Hit::TitleLayout(_) | Hit::TitleNavToggle | Hit::TitleNewChat | Hit::TitleOpenInEditor)
                            // Back / Forward while enabled (VS Code's action bar skips disabled ones)
                            || matches!(h, Hit::TitleNav(i) if wb.title_paint.nav.is_some_and(|n| n[(*i as usize).min(1)].1)))
                })
                .copied()
                .collect();
            hits.sort_by(|a, b| a.0.x.total_cmp(&b.0.x));
            for (r, h) in hits {
                let (id, radius) = match h {
                    Hit::MenuTitle(i) => (format!("menu:{}", wb.menu_titles.get(i).copied().unwrap_or("")), m.px(6.0)),
                    Hit::CommandCenter => ("commandCenter".to_string(), m.px(8.0)),
                    Hit::TitleShare => ("share".to_string(), m.px(8.0)),
                    Hit::TitleAvatars => ("avatars".to_string(), r.h * 0.5),
                    Hit::TitleChat => ("chat".to_string(), m.px(8.0)),
                    Hit::TitleAgentMode => ("agentMode".to_string(), m.px(8.0)),
                    // Agent Mode's title bar
                    Hit::TitleNavToggle => ("navToggle".to_string(), m.px(6.0)),
                    Hit::TitleNewChat => ("newChat".to_string(), m.px(6.0)),
                    Hit::TitleOpenInEditor => ("openInEditor".to_string(), m.px(8.0)),
                    Hit::TitleNav(0) => ("back".to_string(), m.px(6.0)),
                    Hit::TitleNav(_) => ("forward".to_string(), m.px(6.0)),
                    Hit::TitleLayout(0) => ("layout:sidebar".to_string(), m.px(6.0)),
                    Hit::TitleLayout(1) => ("layout:panel".to_string(), m.px(6.0)),
                    _ => ("layout:auxiliaryBar".to_string(), m.px(6.0)),
                };
                let home = h == Hit::CommandCenter;
                out.push(Item { rect: r, id, radius, home });
            }
            // without the command centre, land on the first control after the menus
            if !out.iter().any(|i| i.home)
                && let Some(i) = out.iter().position(|i| !i.id.starts_with("menu:")).or(if out.is_empty() { None } else { Some(0) })
            {
                out[i].home = true;
            }
        }
        ChromePart::ActivityBar => {
            for (r, h) in wb.hits.entries() {
                match h {
                    Hit::Activity(i) => out.push(Item { rect: *r, id: format!("activity:{i}"), radius: m.px(10.0), home: *i == 0 }),
                    Hit::ActivityManage => out.push(Item { rect: *r, id: "manage".into(), radius: m.px(10.0), home: false }),
                    _ => {}
                }
            }
            out.sort_by(|a, b| a.rect.y.total_cmp(&b.rect.y));
        }
        ChromePart::StatusBar => {
            let mut v: Vec<(Rect, String)> = wb
                .status
                .items()
                .iter()
                .filter(|i| i.command.is_some())
                // The 22 px hover pill, not the full-height hit rect

                .filter_map(|i| wb.status.rect_of(&i.id).map(|r| (Rect::new(r.x, (r.y + (r.h - m.px(22.0)) * 0.5).round(), r.w, m.px(22.0)), i.id.clone())))
                .filter(|(r, _)| r.w > 0.0)
                .collect();
            v.sort_by(|a, b| a.0.x.total_cmp(&b.0.x));
            for (k, (r, id)) in v.into_iter().enumerate() {
                out.push(Item { rect: r, id: format!("status:{id}"), radius: m.px(6.0), home: k == 0 });
            }
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stop {
    Title,
    Activity,
    Sidebar,
    Editor,
    Panel,
    Aux,
    Status,
}

const ORDER: [Stop; 7] = [Stop::Title, Stop::Activity, Stop::Sidebar, Stop::Editor, Stop::Panel, Stop::Aux, Stop::Status];

fn available(wb: &Workbench, s: Stop) -> bool {
    let l = &wb.layout;
    match s {
        Stop::Title => l.titlebar.h > 0.0 && !items(wb, ChromePart::TitleBar).is_empty(),
        Stop::Activity => l.activity.w > 0.0 && !items(wb, ChromePart::ActivityBar).is_empty(),
        Stop::Sidebar => wb.sidebar.visible && l.sidebar.w > 0.0,
        Stop::Editor => true,
        Stop::Panel => wb.panel.visible && l.panel.h > 0.0,
        Stop::Aux => wb.aux.visible && l.aux.w > 0.0,
        Stop::Status => l.status.h > 0.0 && !items(wb, ChromePart::StatusBar).is_empty(),
    }
}

fn current(wb: &Workbench) -> Stop {
    match wb.chrome_focus.map(|c| c.part) {
        Some(ChromePart::TitleBar) => Stop::Title,
        Some(ChromePart::ActivityBar) => Stop::Activity,
        Some(ChromePart::StatusBar) => Stop::Status,
        None => match wb.focus {
            Focus::Editor => Stop::Editor,
            Focus::Sidebar => Stop::Sidebar,
            Focus::Panel => Stop::Panel,
            Focus::Aux | Focus::Pane => Stop::Aux,
        },
    }
}

fn enter_chrome(wb: &mut Workbench, part: ChromePart) {
    let its = items(wb, part);
    let index = its.iter().position(|i| i.home).unwrap_or(0);
    wb.chrome_focus = Some(ChromeFocus { part, index });
}

/// F6 (`forward`) / Shift+F6: the next part that is shown.
pub fn cycle(wb: &mut Workbench, cx: &mut Cx, forward: bool) {
    let at = ORDER.iter().position(|s| *s == current(wb)).unwrap_or(3);
    let n = ORDER.len();
    let mut i = at;
    let next = loop {
        i = if forward { (i + 1) % n } else { (i + n - 1) % n };
        if i == at || available(wb, ORDER[i]) {
            break ORDER[i];
        }
    };
    wb.chrome_focus = None;
    match next {
        Stop::Title => enter_chrome(wb, ChromePart::TitleBar),
        Stop::Activity => enter_chrome(wb, ChromePart::ActivityBar),
        Stop::Status => enter_chrome(wb, ChromePart::StatusBar),
        Stop::Sidebar => wb.focus_sidebar(cx),
        Stop::Editor => wb.focus_editor(cx),
        Stop::Panel => wb.focus_panel(cx),
        Stop::Aux => wb.focus_aux(cx),
    }
    cx.request_redraw();
}

/// A key while a chrome part has the focus. Returns true when it was used; chords with
/// Ctrl or Alt (and F-keys) go on to the key bindings.
pub fn key(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    let Some(cf) = wb.chrome_focus else { return false };
    let Event::KeyDown { key, mods, .. } = ev else {
        // typed text belongs to nobody while the chrome has the focus
        return matches!(ev, Event::TextInput(_) | Event::ImePreedit { .. });
    };
    if mods.ctrl || mods.alt || mods.meta || matches!(key, Key::F(_)) || key.is_modifier() {
        return false;
    }
    let its = items(wb, cf.part);
    let n = its.len();
    if n == 0 {
        wb.chrome_focus = None;
        return false;
    }
    let along = |k: &Key| match (cf.part, k) {
        (ChromePart::ActivityBar, Key::Down) | (ChromePart::TitleBar | ChromePart::StatusBar, Key::Right) => Some(1isize),
        (ChromePart::ActivityBar, Key::Up) | (ChromePart::TitleBar | ChromePart::StatusBar, Key::Left) => Some(-1),
        _ => None,
    };
    match key {
        k if along(k).is_some() => {
            let d = along(k).unwrap_or(0);
            let i = (cf.index.min(n - 1) as isize + d).rem_euclid(n as isize) as usize;
            wb.chrome_focus = Some(ChromeFocus { part: cf.part, index: i });
        }
        Key::Home => wb.chrome_focus = Some(ChromeFocus { part: cf.part, index: 0 }),
        Key::End => wb.chrome_focus = Some(ChromeFocus { part: cf.part, index: n - 1 }),
        Key::Enter | Key::Space => {
            let r = its[cf.index.min(n - 1)].rect;
            wb.chrome_focus = None;
            activate(wb, cx, r);
        }
        Key::Escape => {
            wb.chrome_focus = None;
            wb.focus_editor(cx);
        }
        _ => {}
    }
    cx.request_redraw();
    true
}

/// What a click at the centre of `r` does (the mouse path, so every item behaves exactly
/// as it does for the pointer).
fn activate(wb: &mut Workbench, cx: &mut Cx, r: Rect) {
    let pos = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
    let mods = Modifiers::NONE;
    wb.mouse_event(&Event::MouseDown { button: MouseButton::Left, pos, click_count: 1, mods }, cx);
    wb.mouse_event(&Event::MouseUp { button: MouseButton::Left, pos, mods }, cx);
}

/// The focus ring of the focused item: 2 px `focusBorder`, 2 px outside
/// the control, radius + 2). Painted after the chrome, under the popups.
pub fn paint_ring(wb: &mut Workbench, scene: &mut Scene) {
    wb.chrome_ring = None;
    let Some(cf) = wb.chrome_focus else { return };
    let its = items(wb, cf.part);
    let Some(it) = its.get(cf.index.min(its.len().saturating_sub(1))) else { return };
    let m = wb.m;
    crate::view_kit::focus_ring(scene, &wb.theme, &m, it.rect, it.radius);
    wb.chrome_ring = Some(it.rect.inset(-m.px(2.0) * 2.0));
}

pub fn dump(wb: &Workbench) -> Value {
    let Some(cf) = wb.chrome_focus else { return json!({ "part": null }) };
    let its = items(wb, cf.part);
    json!({
        "part": match cf.part { ChromePart::TitleBar => "titleBar", ChromePart::ActivityBar => "activityBar", ChromePart::StatusBar => "statusBar" },
        "index": cf.index,
        "item": its.get(cf.index).map(|i| i.id.clone()),
        "items": its.iter().map(|i| i.id.clone()).collect::<Vec<_>>(),
        "ring": wb.chrome_ring.map(|r| json!([r.x, r.y, r.w, r.h])),
    })
}

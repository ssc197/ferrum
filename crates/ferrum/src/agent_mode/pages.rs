//! Pages in the centre: the nav's Customize and Settings rows
//! replace the chat in the centre panel with a page; the chat stays alive behind it (a
//! hidden chat does not lay out). Escape on a page, or "Back to chat" in its header,
//! returns to the chat.
//!
//! * **Customize**: the Agent Customizations view (`agent/customize/view.rs`, a
//!   `SidebarView`) painted into the page's column. Rows that open a file run Open in
//!   Editor first (`agent_mode::commands::gate`).
//! * **Settings**: the Settings editor (`settings_ui`) painted into the page
//!   rect: an instance of its own, so the IDE's Settings tab is untouched.
//! * **Projects**: the projects of the chat index and the recent lists, local and remote
//!   (`agent_mode::projects`, A6).

use crate::settings_ui::SettingsEditor;
use crate::settings_ui::schema_view::Scope;
use crate::theme::UiTheme;
use crate::workbench::pane::EditorPane;
use crate::workbench::{Focus, UI_SEMIBOLD, Workbench};
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene};
use serde_json::{Value, json};

/// What the centre shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentPage {
    #[default]
    Chat,
    Projects,
    Customize,
    /// The Vault view (`vault::sidebar`), hosted like Customize.
    Vault,
    Settings,
}

impl AgentPage {
    pub fn name(self) -> &'static str {
        match self {
            AgentPage::Chat => "chat",
            AgentPage::Projects => "projects",
            AgentPage::Customize => "customize",
            AgentPage::Vault => "vault",
            AgentPage::Settings => "settings",
        }
    }

    fn title(self) -> &'static str {
        match self {
            AgentPage::Chat => "Chat",
            AgentPage::Projects => "Projects",
            AgentPage::Customize => "Customize",
            AgentPage::Vault => "Vault",
            AgentPage::Settings => "Settings",
        }
    }
}

/// The pages' state (`wb.am.pages`).
#[derive(Default)]
pub struct Pages {
    pub page: AgentPage,
    /// The Settings page's editor, created when first shown.
    settings: Option<Box<SettingsEditor>>,
    /// As painted: the page, its body and the header's "Back to chat" button.
    rect: Rect,
    body: Rect,
    back: Rect,
    back_hover: bool,
    /// The Projects page.
    pub projects: super::projects::ProjectsPage,
}

/// The page on screen.
pub fn page(wb: &Workbench) -> AgentPage {
    if wb.mode == super::WindowMode::Agent { wb.am.pages.page } else { AgentPage::Chat }
}

/// Is a page (not the chat) in the centre?
pub fn on_page(wb: &Workbench) -> bool {
    page(wb) != AgentPage::Chat
}

/// Show `p` in the centre with the keyboard in it. In the IDE, the IDE's own place for it.
pub fn show(wb: &mut Workbench, cx: &mut Cx, p: AgentPage) {
    if wb.mode != super::WindowMode::Agent {
        match p {
            AgentPage::Settings => crate::settings_ui::open(wb, cx, Scope::User, None),
            AgentPage::Customize => {
                if let Some(i) = wb.sidebar.index_of(crate::agent::customize::VIEW_ID) {
                    wb.sidebar.active = i;
                    wb.focus_sidebar(cx);
                }
            }
            AgentPage::Vault => crate::vault::show(wb, cx),
            _ => {}
        }
        return;
    }
    if p == AgentPage::Vault && wb.sidebar.index_of(crate::vault::sidebar::VIEW_ID).is_none() {
        // no Vault view (Vault is off, or this is a collaboration guest window): nothing to show
        return;
    }
    if p == AgentPage::Projects {
        super::projects::shown(wb);
    }
    if p == AgentPage::Settings && wb.am.pages.settings.is_none() {
        wb.am.pages.settings = Some(Box::new(SettingsEditor::new(Scope::User)));
    }
    // first time on screen: the Customize view scans (as when the IDE shows it)
    page_focus(wb, p, true);
    // the page that was on screen gives the keyboard back to its view
    if p != wb.am.pages.page {
        page_focus(wb, wb.am.pages.page, false);
    }
    wb.am.pages.page = p;
    wb.focus_aux(cx);
    cx.request_redraw();
}

/// The side bar view a page hosts.
fn hosted_id(p: AgentPage) -> Option<&'static str> {
    match p {
        AgentPage::Customize => Some(crate::agent::customize::VIEW_ID),
        AgentPage::Vault => Some(crate::vault::sidebar::VIEW_ID),
        _ => None,
    }
}

/// Tell the view page `p` hosts that it gained or lost the keyboard.
fn page_focus(wb: &mut Workbench, p: AgentPage, on: bool) {
    if let Some(i) = hosted_id(p).and_then(|id| wb.sidebar.index_of(id)) {
        crate::workbench::views::with_sidebar(wb, i, |v, wb| v.on_focus(wb, on));
    }
}

/// Back to the chat, the keyboard in its composer.
pub fn close(wb: &mut Workbench, cx: &mut Cx) {
    let p = wb.am.pages.page;
    page_focus(wb, p, false);
    wb.am.pages.page = AgentPage::Chat;
    crate::agent::open_chat(wb, cx);
    cx.request_redraw();
}

/// `workbench.action.openSettings "<query>"` in Agent Mode: the page's search.
pub fn settings_query(wb: &mut Workbench, q: &str) {
    if let Some(s) = wb.am.pages.settings.as_mut() {
        s.set_query(q);
    }
}

/// The body of a page: Settings fills the page below its header; Customize is a centred
/// column of at most 760.
fn body(wb: &Workbench, rect: Rect, p: AgentPage) -> Rect {
    let m = wb.m;
    let head = m.px(44.0);
    let b = Rect::new(rect.x, rect.y + head, rect.w, (rect.h - head).max(0.0));
    if p == AgentPage::Settings { b } else { super::layout::column(wb, b) }
}

/// Paint the page into the centre panel `rect`. False when the chat is on screen (the
/// caller paints it).
pub fn paint(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, th: &UiTheme, rect: Rect) -> bool {
    let p = page(wb);
    if p == AgentPage::Chat {
        return false;
    }
    let m = wb.m;
    crate::view_kit::panel(scene, rect, th.editor_bg);
    // header: the title, "Back to chat" at the right, a divider below
    let head = Rect::new(rect.x, rect.y, rect.w, m.px(44.0));
    let tl = cx.text().shape(p.title(), UI_SEMIBOLD, m.ui, th.text_strong);
    scene.draw_text_line(&tl, Point::new(head.x + m.px(16.0), head.y), head.h);
    let bl = cx.text().shape("Back to chat", FontId::UI, m.px(12.0), th.desc_fg);
    let bw = bl.width().ceil() + m.px(20.0);
    let back = Rect::new((head.right() - m.px(12.0) - bw).round(), (head.y + (head.h - m.px(26.0)) * 0.5).round(), bw, m.px(26.0));
    if wb.am.pages.back_hover {
        scene.fill_rounded(back, m.px(8.0), crate::workbench::paint::toolbar_hover(th));
    }
    scene.draw_text_line(&bl, Point::new(back.x + m.px(10.0), back.y), back.h);
    scene.fill_rect(Rect::new(rect.x, head.bottom() - 1.0, rect.w, 1.0), th.panel_divider);
    let b = body(wb, rect, p);
    let focused = wb.focus == Focus::Aux && wb.quick.is_none() && wb.modal.is_none() && wb.window_focused;
    if p == AgentPage::Projects {
        scene.push_clip(Rect::new(rect.x, rect.y, rect.w, rect.h));
        super::projects::paint(wb, scene, cx, th, (head, back), b, focused);
        scene.pop_clip();
    }
    scene.push_clip(Rect::new(rect.x, head.bottom(), rect.w, (rect.bottom() - head.bottom()).max(0.0)));
    match p {
        AgentPage::Settings => {
            if let Some(mut s) = wb.am.pages.settings.take() {
                s.paint(wb, scene, cx, b, focused);
                wb.am.pages.settings = Some(s);
            }
        }
        AgentPage::Customize | AgentPage::Vault => {
            if let Some(i) = hosted_id(p).and_then(|id| wb.sidebar.index_of(id)) {
                crate::workbench::views::with_sidebar(wb, i, |v, wb| v.paint(wb, scene, cx, b, focused));
            }
        }
        _ => {}
    }
    scene.pop_clip();
    crate::view_kit::panel_finish(scene, rect, m.px(crate::workbench::paint::PANEL_RADIUS), th.frame_bg, th.panel_outline);
    let pg = &mut wb.am.pages;
    pg.rect = rect;
    pg.body = b;
    pg.back = back;
    true
}

/// Run `f` with the page's hosted view. None on the chat.
fn with_view<R>(wb: &mut Workbench, f: impl FnOnce(&mut dyn PageView, &mut Workbench, Rect) -> R) -> Option<R> {
    let b = wb.am.pages.body;
    match page(wb) {
        AgentPage::Settings => {
            let mut s = wb.am.pages.settings.take()?;
            let r = f(&mut Settings(s.as_mut()), wb, b);
            wb.am.pages.settings = Some(s);
            Some(r)
        }
        p @ (AgentPage::Customize | AgentPage::Vault) => {
            let i = wb.sidebar.index_of(hosted_id(p)?)?;
            crate::workbench::views::with_sidebar(wb, i, |v, wb| f(&mut Customize(v), wb, b))
        }
        _ => None,
    }
}

/// The two hosted kinds behind one interface.
trait PageView {
    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool;
}

struct Settings<'a>(&'a mut SettingsEditor);
struct Customize<'a>(&'a mut dyn crate::workbench::views::SidebarView);

impl PageView for Settings<'_> {
    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        self.0.event(wb, ev, cx, rect)
    }
}

impl PageView for Customize<'_> {
    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        self.0.event(wb, ev, cx, rect)
    }
}

/// A key (or text) for the page with the keyboard. Escape the view does not use returns
/// to the chat.
pub fn key(wb: &mut Workbench, ev: &Event, cx: &mut Cx) {
    let used = if page(wb) == AgentPage::Projects { super::projects::key(wb, ev, cx) } else { with_view(wb, |v, wb, r| v.event(wb, ev, cx, r)).unwrap_or(false) };
    if !used && matches!(ev, Event::KeyDown { key: Key::Escape, .. }) {
        close(wb, cx);
    }
    cx.request_redraw();
}

/// Pointer events over the centre while a page is shown. True when the page took it.
pub fn pointer(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    if !on_page(wb) {
        return false;
    }
    let pos = ev.pos();
    match ev {
        Event::MouseMove { pos: p, .. } => {
            let h = wb.am.pages.back.contains(*p);
            if h != wb.am.pages.back_hover {
                wb.am.pages.back_hover = h;
                cx.request_redraw();
            }
        }
        Event::MouseDown { pos: p, button: MouseButton::Left, .. } if wb.am.pages.back.contains(*p) => {
            close(wb, cx);
            return true;
        }
        _ => {}
    }
    if matches!(ev, Event::MouseDown { .. }) && pos.is_some_and(|p| wb.am.pages.rect.contains(p)) && wb.focus != Focus::Aux {
        wb.focus_aux(cx);
    }
    if page(wb) == AgentPage::Projects {
        super::projects::pointer(wb, ev, cx);
        cx.request_redraw();
        return true;
    }
    with_view(wb, |v, wb, r| v.event(wb, ev, cx, r));
    cx.request_redraw();
    true
}

/// `when` keys of the page with the keyboard (a search field is an input).
pub fn context_keys(wb: &Workbench, keys: &mut crate::keymap::ContextKeys) {
    if !on_page(wb) || wb.focus != Focus::Aux {
        return;
    }
    match page(wb) {
        AgentPage::Settings => {
            if let Some(s) = wb.am.pages.settings.as_ref() {
                s.context_keys(true, keys);
            }
        }
        p @ (AgentPage::Customize | AgentPage::Vault) => {
            let v = hosted_id(p).and_then(|id| wb.sidebar.index_of(id)).and_then(|i| wb.sidebar.views.get(i)).and_then(|v| v.as_ref());
            if let Some(v) = v {
                v.context_keys(true, keys);
            }
        }
        _ => {}
    }
}

/// dump-state `/agentMode/pages`: the page's rects and its hosted view's state.
pub fn dump(wb: &mut Workbench) -> Value {
    let r = |r: Rect| json!([r.x, r.y, r.w, r.h]);
    let p = page(wb);
    let settings = match (&wb.am.pages.settings, p) {
        (Some(s), AgentPage::Settings) => s.dump(wb),
        _ => Value::Null,
    };
    let pg = &wb.am.pages;
    json!({
        "page": p.name(),
        "rect": (p != AgentPage::Chat).then(|| r(pg.rect)),
        "body": (p != AgentPage::Chat).then(|| r(pg.body)),
        "back": (p != AgentPage::Chat).then(|| r(pg.back)),
        "settings": settings,
    })
}

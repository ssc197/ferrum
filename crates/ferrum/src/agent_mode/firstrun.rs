//! The startup choice and the first-run page.
//!
//! A window resolves its mode once, in `Workbench::new`: `--agent` / `--ide` win; a
//! scripted, headless, unattended, joining or remote window, or one given a path, is the
//! IDE; otherwise the USER setting `ferrum.startupMode` decides, and "ask" (the default,
//! also for an existing user who upgrades) paints this page instead of the workbench: no
//! folder is restored and no service starts until the answer. A workspace's
//! `.vscode/settings.json` is never read for it (the key is restricted and read from the
//! user layer only).

use super::WindowMode;
use crate::features::{Feature, Features};
use crate::icons::{self, Icon};
use crate::theme::UiTheme;
use crate::workbench::{StartOptions, UI_SEMIBOLD, Workbench};
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene};
use ferrum_workspace::Settings;
use serde_json::{Value, json};

/// The USER setting: `"ask"` (default) | `"ide"` | `"agent"`.
pub const SETTING: &str = "ferrum.startupMode";
/// "Choose How Ferrum Starts...".
pub const CHOOSE: &str = "ferrum.mode.chooseStartup";

/// How a window starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Startup {
    Mode(WindowMode),
    /// The first-run page, IDE mode underneath until the answer.
    Ask,
}

impl Startup {
    pub fn mode(self) -> WindowMode {
        match self {
            Startup::Mode(m) => m,
            Startup::Ask => WindowMode::Ide,
        }
    }
}

/// `ferrum.startupMode` as the user's own settings file says it (`None`: unset or not a
/// string). The workspace layer is never consulted.
pub fn user_setting(settings: &Settings) -> Option<String> {
    ferrum_workspace::settings::lookup(settings.user_layer(), SETTING).and_then(|v| v.as_str().map(str::to_string))
}

/// The startup resolution of 4.2 (pure: the table-driven tests call it).
pub fn resolve(start: &StartOptions, setting: Option<&str>, feats: crate::features::Features) -> Startup {
    resolve_choosing(start, setting, feats, false)
}

/// [`resolve`], where `choice` says the first-run page also offers the features (a genuine first
/// start): with Agents off the page is still shown for them, without the mode question.
pub fn resolve_choosing(start: &StartOptions, setting: Option<&str>, feats: crate::features::Features, choice: bool) -> Startup {
    let agents = feats.on(crate::features::Feature::Agents);
    // No Agent Mode and no question about it with Agents off (`--agent` is told why at start).
    if !agents && !choice {
        return Startup::Mode(WindowMode::Ide);
    }
    if let Some(m) = start.mode {
        return Startup::Mode(if agents { m } else { WindowMode::Ide });
    }
    let not_interactive = start.headless || start.test_mode || start.unattended || start.model.is_some();
    let named = start.join.is_some() || start.open_url.is_some() || start.remote.is_some() || !start.paths.is_empty();
    if not_interactive || named {
        return Startup::Mode(WindowMode::Ide);
    }
    if !agents {
        return Startup::Ask;
    }
    match setting {
        Some("agent") => Startup::Mode(WindowMode::Agent),
        Some("ide") => Startup::Mode(WindowMode::Ide),
        _ => Startup::Ask,
    }
}

/// The page's state while it is on screen.
#[derive(Clone, Debug, Default)]
pub struct FirstRun {
    /// 0: IDE, 1: Agent mode.
    pub focused: usize,
    pub hover: Option<usize>,
    pub cards: [Rect; 2],
    /// The real first run: the window's start (`open_start_paths` / `agent_mode::start`)
    /// waits for the answer. False when a test forced the page over a started window.
    pub deferred: bool,
    /// The features step, when this start offers one (a genuine first start).
    pub features: Option<FeatureStep>,
}

/// The second step: "Choose features".
#[derive(Clone, Debug)]
pub struct FeatureStep {
    /// The checkboxes shown, in order.
    pub offered: Vec<Feature>,
    pub on: Features,
    /// Is the step on screen (the mode question is answered, or skipped with Agents off)?
    pub active: bool,
    /// The mode question is part of this page (Agents was on at the start).
    pub asked: bool,
    /// The answer to the mode question and whether to remember it.
    pub mode: (WindowMode, bool),
    /// 0..offered.len(): a checkbox; offered.len(): Continue.
    pub focused: usize,
    pub hover: Option<usize>,
    pub rows: Vec<Rect>,
    pub button: Rect,
}

impl FeatureStep {
    fn new(defaults: Features, agents_on: bool) -> FeatureStep {
        let offered: Vec<Feature> = crate::features::offered().collect();
        let n = offered.len();
        FeatureStep {
            offered,
            on: defaults,
            // With Agents off there is no mode to ask: the page starts here.
            active: !agents_on,
            asked: agents_on,
            mode: (WindowMode::Ide, false),
            focused: 0,
            hover: None,
            rows: vec![Rect::default(); n],
            button: Rect::default(),
        }
    }

    /// Agent Mode was chosen: Agents is on and cannot be turned off.
    fn agents_forced(&self) -> bool {
        self.mode.0 == WindowMode::Agent
    }

    /// Agents is ticked (or forced on by Agent Mode).
    fn agents_ticked(&self) -> bool {
        self.on.on(Feature::Agents) || self.agents_forced()
    }

    /// Vault needs Agents: with Agents unticked its box is disabled and unticked.
    fn needs_agents(&self, f: Feature) -> bool {
        f == Feature::Vault && !self.agents_ticked()
    }

    fn enabled(&self, f: Feature) -> bool {
        !(f == Feature::Agents && self.agents_forced()) && !self.needs_agents(f)
    }

    fn checked(&self, f: Feature) -> bool {
        if self.needs_agents(f) {
            return false;
        }
        self.on.on(f) || (f == Feature::Agents && self.agents_forced())
    }

    /// What Continue writes for a box: what is shown, except Vault, whose own tick is kept while
    /// Agents is unticked (the box is disabled then, and the user never unticked it).
    fn stored(&self, f: Feature) -> bool {
        if f == Feature::Vault { self.on.on(f) } else { self.checked(f) }
    }

    /// What a disabled box says in place of the feature's description.
    fn note(&self, f: Feature) -> &'static str {
        if self.needs_agents(f) { VAULT_NEEDS_AGENTS } else { AGENTS_FORCED }
    }
}

impl FirstRun {
    /// The page for a start: `choice` adds the features step, ticked as `defaults` says.
    pub fn for_start(deferred: bool, choice: bool, feats: Features, defaults: Features) -> FirstRun {
        let features = choice.then(|| FeatureStep::new(defaults, feats.on(Feature::Agents)));
        FirstRun { deferred, features, ..Default::default() }
    }
}

const TITLES: [&str; 2] = ["IDE", "Agent mode"];
const TEXTS: [&str; 2] = [
    "The full editor: files, search, source control, terminal, language servers, with the agent chat at the side.",
    "A chat-first window. Work with Claude Code or Codex on a project or with no project at all. The editor is one click away.",
];
const IDS: [&str; 2] = ["ide", "agent"];

/// Is the first-run page on screen?
pub fn shown(wb: &Workbench) -> bool {
    wb.am.first_run.is_some()
}

/// The page's geometry: a column 720 wide (min: window − 48), top at 22 % of the
/// height; two cards 348 × 208, 24 apart, stacked below 760 px window width.
fn layout(wb: &Workbench) -> (Rect, [Rect; 2], f32) {
    let m = wb.m;
    let w = wb.size.w;
    let col_w = m.px(720.0).min(w - m.px(48.0)).max(0.0);
    let col = Rect::new(((w - col_w) * 0.5).round(), (wb.size.h * 0.22).round(), col_w, 0.0);
    let cards_y = col.y + m.px(56.0) + m.px(20.0) + m.px(34.0) + m.px(8.0) + m.px(20.0) + m.px(40.0);
    let (cw, ch, gap) = (m.px(348.0), m.px(208.0), m.px(24.0));
    let cards = if w < 760.0 {
        let cw = col_w.min(cw.max(col_w));
        let x = col.x;
        [Rect::new(x, cards_y, cw, ch), Rect::new(x, cards_y + ch + gap, cw, ch)]
    } else {
        let x = (col.x + (col_w - (2.0 * cw + gap)) * 0.5).round();
        [Rect::new(x, cards_y, cw, ch), Rect::new(x + cw + gap, cards_y, cw, ch)]
    };
    let foot_y = cards[1].bottom() + m.px(24.0);
    (col, cards, foot_y)
}

/// Paint the page instead of the workbench (title bar: logo only).
pub fn paint(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, th: &UiTheme) {
    let m = wb.m;
    let t = Rect::new(0.0, 0.0, wb.size.w, m.title_h.min(wb.size.h));
    let ms = m.px(18.0);
    let logo = Rect::new(t.x + m.px(14.0), t.y + ((t.h - ms) * 0.5).round(), ms, ms);
    let mark_px = (logo.w * cx.scale_factor()).round().max(1.0) as u32;
    scene.image(logo, &crate::brand::image(crate::brand::title_mark(mark_px), mark_px));
    let (col, cards, foot_y) = layout(wb);
    if wb.am.first_run.as_ref().and_then(|f| f.features.as_ref()).is_some_and(|f| f.active) {
        return paint_features(wb, scene, cx, th, col);
    }
    let Some(fr) = wb.am.first_run.as_mut() else { return };
    fr.cards = cards;
    let (focused, hover) = (fr.focused, fr.hover);
    // the mark, the question, the line under it
    let big = m.px(56.0);
    let mark = Rect::new((col.x + (col.w - big) * 0.5).round(), col.y, big, big);
    let px = (big * cx.scale_factor()).round().max(1.0) as u32;
    scene.image(mark, &crate::brand::image(crate::brand::Mark::Full, px));
    let mut y = mark.bottom() + m.px(20.0);
    let q = cx.text().shape("How do you want to use Ferrum?", UI_SEMIBOLD, m.px(28.0), th.text_strong);
    scene.draw_text_line(&q, Point::new((col.x + (col.w - q.width()) * 0.5).round(), y), m.px(34.0));
    y += m.px(34.0) + m.px(8.0);
    let s = cx.text().shape("You can switch at any time.", FontId::UI, m.px(15.0), th.desc_fg);
    scene.draw_text_line(&s, Point::new((col.x + (col.w - s.width()) * 0.5).round(), y), m.px(20.0));
    // the two cards
    for (i, r) in cards.iter().enumerate() {
        let fill = if hover == Some(i) { th.list_hover_bg } else { th.surface_card };
        scene.fill_rounded(*r, m.px(14.0), fill);
        scene.border(*r, 1.0, m.px(14.0), th.panel_border);
        if i == focused && wb.window_focused {
            scene.border(*r, 1.0, m.px(14.0), th.focus_border);
        }
        let (px, py) = (m.px(24.0), m.px(22.0));
        let isz = m.px(28.0);
        icons::draw(scene, if i == 0 { Icon::Files } else { Icon::Chat }, Rect::new(r.x + px, r.y + py, isz, isz), th.desc_fg);
        let mut ty = r.y + py + isz + m.px(16.0);
        let title = cx.text().shape(TITLES[i], UI_SEMIBOLD, m.px(17.0), th.text_strong);
        scene.draw_text_line(&title, Point::new(r.x + px, ty), m.px(22.0));
        ty += m.px(22.0) + m.px(8.0);
        let room = r.w - 2.0 * px;
        let lines = crate::view_kit::wrap_detail(TEXTS[i], room, |s| cx.text().shape(s, FontId::UI, m.ui, th.desc_fg).width());
        for l in lines.iter().take(3) {
            let sl = cx.text().shape(l, FontId::UI, m.ui, th.desc_fg);
            scene.draw_text_line(&sl, Point::new(r.x + px, ty), m.px(20.0));
            ty += m.px(20.0);
        }
        if i == 1 {
            let n = cx.text().shape("Starts fastest, uses the least memory", FontId::UI, m.px(12.0), th.text_subtle);
            scene.draw_text_line(&n, Point::new(r.x + px, r.bottom() - py - m.px(18.0)), m.px(18.0));
        }
    }
    let f = cx.text().shape("Ferrum remembers this. Change it with the command 'Choose how Ferrum starts'.", FontId::UI, m.px(12.0), th.text_subtle);
    scene.draw_text_line(&f, Point::new((col.x + (col.w - f.width()) * 0.5).round(), foot_y), m.px(18.0));
}

/// Input while the page is on screen: everything goes here. True when used.
pub fn event(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    let Some(fr) = wb.am.first_run.as_mut() else { return false };
    if fr.features.as_ref().is_some_and(|f| f.active) {
        return features_event(wb, ev, cx);
    }
    match ev {
        Event::KeyDown { key, mods, .. } => {
            match key {
                Key::Left | Key::Up => fr.focused = 0,
                Key::Right | Key::Down => fr.focused = 1,
                Key::Tab => fr.focused = if mods.shift { fr.focused.saturating_sub(1) } else { (fr.focused + 1).min(1) },
                Key::Enter | Key::Space => {
                    let mode = if fr.focused == 0 { WindowMode::Ide } else { WindowMode::Agent };
                    pick(wb, cx, mode, true);
                }
                Key::Escape => choose(wb, cx, WindowMode::Ide, false),
                _ => {}
            }
            cx.request_redraw();
            true
        }
        Event::MouseMove { pos, .. } => {
            let h = fr.cards.iter().position(|r| r.contains(*pos));
            if h != fr.hover {
                fr.hover = h;
                cx.request_redraw();
            }
            true
        }
        Event::MouseDown { pos, button: MouseButton::Left, .. } => {
            if let Some(i) = fr.cards.iter().position(|r| r.contains(*pos)) {
                fr.focused = i;
                pick(wb, cx, if i == 0 { WindowMode::Ide } else { WindowMode::Agent }, true);
            }
            cx.request_redraw();
            true
        }
        Event::MouseDown { .. } | Event::MouseUp { .. } | Event::Scroll { .. } | Event::TextInput(_) | Event::KeyUp { .. } => true,
        _ => false,
    }
}

/// The answer to the mode question: with a features step the page moves on to it (the answer is
/// applied by Continue); without one it is applied now.
fn pick(wb: &mut Workbench, cx: &mut Cx, mode: WindowMode, remember: bool) {
    if let Some(st) = wb.am.first_run.as_mut().and_then(|f| f.features.as_mut())
        && !st.active
    {
        st.mode = (mode, remember);
        st.active = true;
        st.focused = st.offered.iter().position(|f| st.enabled(*f)).unwrap_or(st.offered.len());
        cx.request_redraw();
        return;
    }
    choose(wb, cx, mode, remember);
}

// ---------------------------------------------------------------- the features step

/// The step's geometry: the rows of checkboxes under the heading and the button under them.
fn features_layout(wb: &Workbench, col: Rect, n: usize) -> (Vec<Rect>, Rect) {
    let m = wb.m;
    let top = col.y + m.px(56.0) + m.px(20.0) + m.px(34.0) + m.px(8.0) + m.px(20.0) + m.px(24.0);
    let (w, h) = (col.w.min(m.px(560.0)), m.px(64.0));
    let x = (col.x + (col.w - w) * 0.5).round();
    let rows: Vec<Rect> = (0..n).map(|i| Rect::new(x, top + h * i as f32, w, h)).collect();
    let y = top + h * n as f32 + m.px(24.0);
    let bw = m.px(120.0);
    (rows, Rect::new((col.x + (col.w - bw) * 0.5).round(), y, bw, m.px(36.0)))
}

fn paint_features(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, th: &UiTheme, col: Rect) {
    let m = wb.m;
    let n = wb.am.first_run.as_ref().and_then(|f| f.features.as_ref()).map_or(0, |f| f.offered.len());
    let (rows, button) = features_layout(wb, col, n);
    let focus = wb.window_focused;
    let Some(st) = wb.am.first_run.as_mut().and_then(|f| f.features.as_mut()) else { return };
    st.rows = rows.clone();
    st.button = button;
    let big = m.px(56.0);
    let mark = Rect::new((col.x + (col.w - big) * 0.5).round(), col.y, big, big);
    let px = (big * cx.scale_factor()).round().max(1.0) as u32;
    scene.image(mark, &crate::brand::image(crate::brand::Mark::Full, px));
    let mut y = mark.bottom() + m.px(20.0);
    let q = cx.text().shape("Choose features", UI_SEMIBOLD, m.px(28.0), th.text_strong);
    scene.draw_text_line(&q, Point::new((col.x + (col.w - q.width()) * 0.5).round(), y), m.px(34.0));
    y += m.px(34.0) + m.px(8.0);
    let s = cx.text().shape("You can change these at any time in the Extensions view.", FontId::UI, m.px(15.0), th.desc_fg);
    scene.draw_text_line(&s, Point::new((col.x + (col.w - s.width()) * 0.5).round(), y), m.px(20.0));
    for (i, r) in rows.iter().enumerate() {
        let f = st.offered[i];
        let (enabled, checked) = (st.enabled(f), st.checked(f));
        if st.hover == Some(i) && enabled {
            scene.fill_rounded(*r, m.px(8.0), th.list_hover_bg);
        }
        if focus && st.focused == i {
            scene.border(*r, 1.0, m.px(8.0), th.focus_border);
        }
        let bx = m.px(16.0);
        let boxr = Rect::new(r.x + m.px(12.0), r.y + m.px(12.0), bx, bx);
        if checked {
            scene.fill_rounded(boxr, m.px(4.0), if enabled { th.fg } else { th.fg.fade(0.5) });
            crate::view_kit::draw_glyph(scene, crate::view_kit::Glyph::Check, boxr.inset(m.px(2.0)), th.editor_bg);
        } else {
            scene.border(boxr, 1.0, m.px(4.0), th.switch_off_border);
        }
        let tx = boxr.right() + m.px(12.0);
        let title = cx.text().shape(f.title(), UI_SEMIBOLD, m.px(14.0), if enabled { th.text_strong } else { th.text_strong.fade(0.6) });
        scene.draw_text_line(&title, Point::new(tx, r.y + m.px(8.0)), m.px(20.0));
        let text = if enabled { crate::extensions_view::description(f) } else { st.note(f) };
        let room = r.right() - m.px(12.0) - tx;
        let lines = crate::view_kit::wrap_detail(text, room, |s| cx.text().shape(s, FontId::UI, m.ui, th.desc_fg).width());
        for (k, l) in lines.iter().take(2).enumerate() {
            let sl = cx.text().shape(l, FontId::UI, m.ui, th.desc_fg);
            scene.draw_text_line(&sl, Point::new(tx, r.y + m.px(28.0) + m.px(18.0) * k as f32), m.px(18.0));
        }
    }
    // The one primary button of the page.
    crate::view_kit::paint_button(scene, cx, th, &m, button, "Continue", st.hover == Some(n), true);
    if focus && st.focused == n {
        crate::view_kit::focus_ring(scene, th, &m, button, m.px(8.0));
    }
}

/// Shown in place of Agents' description while Agent mode forces it on.
const AGENTS_FORCED: &str = "Agent Mode needs Agents.";
/// Shown in place of Vault's description while Agents is unticked.
const VAULT_NEEDS_AGENTS: &str = "Vault needs Agents.";

fn features_event(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    let Some(st) = wb.am.first_run.as_mut().and_then(|f| f.features.as_mut()) else { return false };
    let n = st.offered.len();
    let toggle = |st: &mut FeatureStep, i: usize| {
        let f = st.offered[i];
        if st.enabled(f) {
            st.on = st.on.with(f, !st.on.on(f));
        }
    };
    match ev {
        Event::KeyDown { key, mods, .. } => {
            match key {
                Key::Up => st.focused = st.focused.saturating_sub(1),
                Key::Down => st.focused = (st.focused + 1).min(n),
                // Tab and Shift+Tab go round the checkboxes and Continue, skipping a disabled one.
                Key::Tab => {
                    for _ in 0..=n {
                        st.focused = if mods.shift { (st.focused + n) % (n + 1) } else { (st.focused + 1) % (n + 1) };
                        if st.focused == n || st.enabled(st.offered[st.focused]) {
                            break;
                        }
                    }
                }
                Key::Space if st.focused < n => toggle(st, st.focused),
                Key::Space | Key::Enter => {
                    continue_features(wb, cx);
                    return true;
                }
                // Back to the mode question when it was asked (choosing IDE there enables Agents
                // again); otherwise the page is left and the defaults written at start stand.
                Key::Escape => {
                    if st.asked {
                        st.active = false;
                        st.mode = (WindowMode::Ide, false);
                    } else {
                        choose(wb, cx, WindowMode::Ide, false);
                        return true;
                    }
                }
                _ => {}
            }
            cx.request_redraw();
            true
        }
        Event::MouseMove { pos, .. } => {
            let h = if st.button.contains(*pos) { Some(n) } else { st.rows.iter().position(|r| r.contains(*pos)) };
            if h != st.hover {
                st.hover = h;
                cx.request_redraw();
            }
            true
        }
        Event::MouseDown { pos, button: MouseButton::Left, .. } => {
            if st.button.contains(*pos) {
                continue_features(wb, cx);
                return true;
            }
            if let Some(i) = st.rows.iter().position(|r| r.contains(*pos)) {
                st.focused = i;
                toggle(st, i);
            }
            cx.request_redraw();
            true
        }
        Event::MouseDown { .. } | Event::MouseUp { .. } | Event::Scroll { .. } | Event::TextInput(_) | Event::KeyUp { .. } => true,
        _ => false,
    }
}

/// [Continue]: the keys of the checkboxes shown are written, the window follows them through the
/// one place that changes feature state ([`crate::features::apply`]), then the mode answer applies.
fn continue_features(wb: &mut Workbench, cx: &mut Cx) {
    let Some(st) = wb.am.first_run.as_ref().and_then(|f| f.features.clone()) else { return };
    for f in &st.offered {
        if let Err(e) = wb.settings.set_user(f.setting(), Value::Bool(st.stored(*f))) {
            wb.notify(crate::notify::Level::Warning, &format!("Could not save {}: {e:#}", f.title()));
            // The choice still stands for this session.
            let chosen = st.offered.iter().fold(wb.features, |acc, g| acc.with(*g, st.stored(*g)));
            crate::features::keep_unsaved_choice(chosen);
            break;
        }
    }
    let new = Features::from_user(&wb.settings);
    crate::features::apply(wb, cx, new);
    wb.apply_settings(cx);
    choose(wb, cx, st.mode.0, st.mode.1);
}

/// The answer: `remember` writes `ferrum.startupMode` to the user settings; the window
/// continues in `mode` (the IDE exactly as a start without the page; Agent Mode as
/// `ferrum --agent`).
pub fn choose(wb: &mut Workbench, cx: &mut Cx, mode: WindowMode, remember: bool) {
    let Some(fr) = wb.am.first_run.take() else { return };
    if remember && let Err(e) = wb.settings.set_user(SETTING, Value::from(mode.name())) {
        wb.notify(crate::notify::Level::Warning, &format!("Could not save how Ferrum starts: {e:#}"));
    }
    // The `ferrum://` handler follows the final Collaboration state; it waited for the answer.
    if fr.deferred {
        crate::features::url_handler_at_start(wb);
    }
    log::info!("first run: {} ({})", mode.name(), if remember { "remembered" } else { "this time only" });
    if fr.deferred {
        wb.mode = mode;
        if mode == WindowMode::Agent {
            super::start(wb, cx);
        } else {
            wb.open_start_paths(cx);
            super::start_journal_scan(wb);
        }
        wb.update_builtin_status();
    } else if mode == WindowMode::Agent {
        super::enter_agent(wb, cx);
    } else {
        super::open_in_editor(wb, cx, None);
    }
    cx.request_redraw();
}

/// "Choose How Ferrum Starts...": a Quick Pick that writes the setting.
pub fn choose_startup_pick(wb: &mut Workbench) {
    use crate::quick_input::QuickItem;
    let cur = user_setting(&wb.settings).unwrap_or_else(|| "ask".into());
    // With Agents off there is no mode to choose.
    let agents = wb.features.on(crate::features::Feature::Agents);
    let items: Vec<QuickItem> = [("ide", "IDE"), ("agent", "Agent Mode"), ("ask", "Ask every time")]
        .iter()
        .filter(|(id, _)| agents || *id == "ide")
        .map(|(id, l)| QuickItem { label: l.to_string(), id: id.to_string(), description: if *id == cur { "current".into() } else { String::new() }, ..Default::default() })
        .collect();
    crate::quick_input::open_pick(wb, "How should Ferrum start?", items, |wb, cx, it| {
        let v = it.id.clone();
        write_setting(wb, cx, &v);
    });
}

/// Write `ferrum.startupMode` (the welcome page's control, the pick, the Settings page).
pub fn write_setting(wb: &mut Workbench, cx: &mut Cx, v: &str) {
    match wb.settings.set_user(SETTING, Value::from(v)) {
        Ok(()) => wb.apply_settings(cx),
        Err(e) => wb.notify(crate::notify::Level::Warning, &format!("Could not save how Ferrum starts: {e:#}")),
    }
    cx.request_redraw();
}

pub fn register(wb: &mut Workbench) {
    use crate::commands::Command;
    let c = &mut wb.commands;
    // With Agents off there is nothing to choose: the command stays (a script may run it) but
    // is not in the palette (it is again when Agents is switched on).
    c.register(
        Command::new(CHOOSE, "Choose How Ferrum Starts...", |wb, _cx, _| choose_startup_pick(wb))
            .category("Ferrum")
            .palette_when(|wb| wb.features.on(crate::features::Feature::Agents)),
    );
    // Scripted tests: the first-run page over the started window (a scripted run never
    // asks).
    c.register(
        Command::new("ferrum.test.firstRun", "Show the First-Run Page (test)", |wb, cx, _| {
            wb.am.first_run = Some(FirstRun::default());
            cx.request_redraw();
        })
        .test_only(),
    );
    c.register(
        Command::new("ferrum.test.firstRunFeatures", "Show the First-Run Page with the features step (test)", |wb, cx, _| {
            wb.am.first_run = Some(FirstRun::for_start(false, true, wb.features, crate::features::default_choice()));
            cx.request_redraw();
        })
        .test_only(),
    );
}

/// dump-state `/firstRun`.
pub fn dump(wb: &Workbench) -> Value {
    let Some(fr) = wb.am.first_run.as_ref() else { return Value::Null };
    let rect = |r: Rect| json!([r.x, r.y, r.w, r.h]);
    let step = fr.features.as_ref().filter(|f| f.active);
    // No mode cards when the mode question was skipped (Agents off).
    let cards: Vec<Value> = if fr.features.as_ref().is_some_and(|f| !f.asked) {
        Vec::new()
    } else {
        (0..2).map(|i| json!({ "id": IDS[i], "title": TITLES[i], "rect": rect(fr.cards[i]) })).collect()
    };
    json!({
        "focused": IDS[fr.focused],
        "deferred": fr.deferred,
        "step": if step.is_some() { "features" } else { "mode" },
        "cards": cards,
        "features": fr.features.as_ref().map(|st| st.offered.iter().enumerate().map(|(i, f)| {
            let mut o = json!({ "id": f.id(), "title": f.title(), "checked": st.checked(*f), "enabled": st.enabled(*f), "rect": rect(st.rows[i]) });
            if !st.enabled(*f) {
                o["note"] = json!(st.note(*f));
            }
            o
        }).collect::<Vec<_>>()),
        "continue": fr.features.as_ref().map(|st| json!({ "rect": rect(st.button) })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> StartOptions {
        StartOptions {
            paths: vec![],
            headless: false,
            size: None,
            restore_last: true,
            test_mode: false,
            remote: None,
            join: None,
            open_url: None,
            unattended: false,
            model: None,
            mode: None,
            agents_off_notice: false,
        }
    }

    /// 2.1: the page appears only for a plain interactive launch whose setting is unset or
    /// "ask"; every other combination starts in a mode without asking.
    #[test]
    fn resolve_ignores_agent_startup_when_agents_are_off() {
        use WindowMode::*;
        let off = crate::features::Features::all().with(crate::features::Feature::Agents, false);
        let mut o = opts();
        assert_eq!(resolve(&o, Some("agent"), off), Startup::Mode(Ide));
        assert_eq!(resolve(&o, None, off), Startup::Mode(Ide), "no question");
        o.mode = Some(Agent);
        assert_eq!(resolve(&o, Some("agent"), off), Startup::Mode(Ide), "--agent");
        // control
        let on = crate::features::Features::all();
        assert_eq!(resolve(&o, None, on), Startup::Mode(Agent));
        o.mode = None;
        assert_eq!(resolve(&o, Some("agent"), on), Startup::Mode(Agent));
    }

    /// With Agents off the page is still shown on a genuine first start (the features step), but
    /// never for a start that names something to open.
    #[test]
    fn resolve_choosing_asks_without_agents_only_for_a_plain_first_start() {
        use WindowMode::*;
        let off = crate::features::Features::all().with(crate::features::Feature::Agents, false);
        let on = crate::features::Features::all();
        let remote = crate::host::launch::RemoteArg { authority: crate::host::Authority::Wsl(Some("Ubuntu".into())), folder: None };
        type Edit = fn(&mut StartOptions);
        let cases: &[(&str, Edit, crate::features::Features, bool, Startup)] = &[
            ("agents off, choice, interactive", |_| {}, off, true, Startup::Ask),
            ("agents off, choice, a path", |o| o.paths = vec!["/tmp".into()], off, true, Startup::Mode(Ide)),
            ("agents off, choice, a link", |o| o.join = Some("x".into()), off, true, Startup::Mode(Ide)),
            ("agents off, choice, --agent", |o| o.mode = Some(Agent), off, true, Startup::Mode(Ide)),
            ("agents off, no choice", |_| {}, off, false, Startup::Mode(Ide)),
            ("agents on, choice, interactive", |_| {}, on, true, Startup::Ask),
            ("agents on, choice, a path", |o| o.paths = vec!["/tmp".into()], on, true, Startup::Mode(Ide)),
        ];
        for (name, edit, feats, choice, want) in cases {
            let mut o = opts();
            edit(&mut o);
            assert_eq!(resolve_choosing(&o, None, *feats, *choice), *want, "{name}");
        }
        let mut o = opts();
        o.remote = Some(remote);
        assert_eq!(resolve_choosing(&o, None, off, true), Startup::Mode(Ide), "--remote");
    }

    #[test]
    fn the_page_appears_only_under_the_conditions_of_2_1() {
        use WindowMode::*;
        type Edit = fn(&mut StartOptions);
        let cases: &[(&str, Edit, Option<&str>, Startup)] = &[
            ("plain, unset", |_| {}, None, Startup::Ask),
            ("plain, ask", |_| {}, Some("ask"), Startup::Ask),
            ("plain, garbage", |_| {}, Some("sometimes"), Startup::Ask),
            ("plain, ide", |_| {}, Some("ide"), Startup::Mode(Ide)),
            ("plain, agent", |_| {}, Some("agent"), Startup::Mode(Agent)),
            ("--agent, unset", |o| o.mode = Some(Agent), None, Startup::Mode(Agent)),
            ("--ide, setting agent", |o| o.mode = Some(Ide), Some("agent"), Startup::Mode(Ide)),
            ("--agent on a script", |o| { o.mode = Some(Agent); o.test_mode = true; o.headless = true }, None, Startup::Mode(Agent)),
            ("--script", |o| { o.test_mode = true; o.headless = true }, None, Startup::Mode(Ide)),
            ("--script, setting agent", |o| { o.test_mode = true; o.headless = true }, Some("agent"), Startup::Mode(Ide)),
            ("--screenshot / --no-render", |o| o.headless = true, None, Startup::Mode(Ide)),
            ("windowed script", |o| { o.test_mode = true; o.unattended = true }, None, Startup::Mode(Ide)),
            ("FERRUM_EXIT_AFTER", |o| o.unattended = true, None, Startup::Mode(Ide)),
            ("a path", |o| o.paths = vec!["/tmp".into()], None, Startup::Mode(Ide)),
            ("a path, setting agent", |o| o.paths = vec!["/tmp".into()], Some("agent"), Startup::Mode(Ide)),
            ("--join", |o| o.join = Some("x".into()), None, Startup::Mode(Ide)),
            (
                "--remote",
                |o| o.remote = Some(crate::host::launch::RemoteArg { authority: crate::host::Authority::Wsl(Some("Ubuntu".into())), folder: None }),
                None,
                Startup::Mode(Ide),
            ),
        ];
        for (name, edit, setting, want) in cases {
            let mut o = opts();
            edit(&mut o);
            assert_eq!(resolve(&o, *setting, crate::features::Features::all()), *want, "{name}");
        }
    }

    /// A workspace `.vscode/settings.json` naming the setting is ignored: only the user's
    /// file counts, and the key is restricted for workspaces.
    #[test]
    fn a_workspace_cannot_choose_the_startup_mode() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("settings.json");
        std::fs::write(&user, "{}").unwrap();
        let ws = d.path().join("ws");
        std::fs::create_dir_all(ws.join(".vscode")).unwrap();
        std::fs::write(ws.join(".vscode/settings.json"), r#"{"ferrum.startupMode": "agent"}"#).unwrap();
        let s = Settings::load(user.clone(), Some(&ws));
        assert_eq!(user_setting(&s), None);
        assert!(crate::trust::is_restricted_key(SETTING));
        assert!(crate::trust::is_restricted_key("ferrum.agentMode.anything"));
        std::fs::write(&user, r#"{"ferrum.startupMode": "ide"}"#).unwrap();
        let mut s = Settings::load(user, Some(&ws));
        assert_eq!(user_setting(&s).as_deref(), Some("ide"), "the user layer only, even in a trusted folder");
        // in Restricted Mode no accessor sees the workspace's value either
        s.set_workspace_restriction(Some(crate::trust::is_restricted_key));
        assert_eq!(s.get_string(SETTING), "ide");
    }

    #[test]
    fn the_setting_defaults_to_ask() {
        let d = ferrum_workspace::settings::default_settings();
        assert_eq!(d[SETTING], "ask");
    }
}

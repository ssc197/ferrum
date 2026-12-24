//! The chat's body when it is a terminal chat.
//! The program's terminal fills the body, a one-line strip under it says where to type
//! and what Ferrum does not do, and an exited chat shows a banner with **Start Again** and
//! **Continue**. There is no composer: keys go to the program.
//!
//! * One [`Ui`] per chat view keeps what the view needs between frames (the focus, the hover,
//!   the rects of the last paint). The terminal itself is the chat's [`Surface`]: this
//!   module takes it out of the chat for the length of one call, so the surface can borrow the
//!   workbench, and puts it back.
//! * **The banner's buttons take Enter or Space only after a focus move** (Tab, or a click on
//!   the banner) made after the banner appeared: keys typed for the program that just exited are
//!   dropped, and none of them starts it again. A Tab or Shift+Tab is a focus move only once the
//!   banner's input guard has passed (the dialogs' [`INPUT_GUARD`], on the workbench clock, from
//!   the banner's first paint and from the window's return): before that it is a key typed for
//!   the program and dropped like the others. A click presses a button only when
//!   its press and its release are both on it, after the guard.
//! * Nothing here polls: a repaint follows an event or a wake, the one timer is the surface's
//!   resize debounce, and a chat that is not shown is `Hidden` (its output wakes nothing).
//! * **A past chat** has no terminal: its page says whose chat it was,
//!   when and where, that it ended when Ferrum closed, and offers Start Again and Continue (with
//!   the same guard as the banner's). With the feature off, or the agent gone from the settings,
//!   one line stands where the buttons would be.
//! * No screen text, and nothing typed, is logged or written down. The dump holds the screen
//!   only in test mode.

use std::time::{Duration, Instant};

use ferrum_gfx::{Cx, Event, FontId, Key, Modifiers, MouseButton, Point, Rect, Scene};
use serde_json::{Value, json};

use super::{GONE_TEXT, PAST_TEXT, State, TermChat, agent as agent_of, shown, shown_id};
use crate::menu::MenuEntry;
use crate::modal::INPUT_GUARD;
use crate::terminal::surface::{StyleCache, Surface, SurfaceGeo};
use crate::workbench::{TIMER_USER_BASE, Workbench};

/// The surface's resize debounce fires this timer (the wake applies the pending size).
pub const TIMER_RESIZE: u64 = TIMER_USER_BASE + 0x7E20;

/// What the strip under the terminal says, the whole of it.
pub const STRIP_TEXT: &str = "Terminal agent \u{b7} type in the terminal above \u{b7} Ferrum does not see or control what it does. Learn more";
/// (Terminal in chat) What the strip says under the Terminal entry's chat, the whole of it.
pub const SHELL_STRIP_TEXT: &str = "Terminal \u{b7} your own shell, with your rights. Ferrum does not see or control what runs here. Learn more";
/// The link at its end.
pub const LEARN_MORE: &str = "Learn more";
/// The banner's buttons.
pub const START_AGAIN: &str = "Start Again";
pub const CONTINUE: &str = "Continue";

/// Where the parts of the body are (logical px, from [`layout`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// The program's terminal.
    pub terminal: Rect,
    /// The slot of a later one-line "send to terminal" field: always `None` in v1. Adding the
    /// field changes this function and one paint call, nothing else.
    pub input: Option<Rect>,
    /// The strip under everything.
    pub strip: Rect,
    /// The line with Start Again and Continue, while the program is not running.
    pub banner: Option<Rect>,
}

/// The body `body` (the chat view under its header) split into its parts: padding 12, the
/// terminal on top, the banner (when there is one) and the strip below it.
pub fn layout(wb: &Workbench, body: Rect) -> Layout {
    let m = wb.m;
    let (pad, gap) = (m.px(12.0), m.px(8.0));
    let (strip_h, banner_h) = (m.px(28.0), m.px(40.0));
    let inner = Rect::new(body.x + pad, body.y + pad, (body.w - pad * 2.0).max(m.px(40.0)), (body.h - pad * 2.0).max(m.px(40.0)));
    let strip = Rect::new(inner.x, (inner.bottom() - strip_h).max(inner.y), inner.w, strip_h);
    let mut bottom = strip.y - gap;
    // a past chat's buttons are on its page, not in a banner
    let banner = shown(wb).filter(|c| c.past.is_none()).and_then(|c| banner_line(wb, c)).map(|_| {
        let r = Rect::new(inner.x, (bottom - banner_h).max(inner.y), inner.w, banner_h);
        bottom = r.y - gap;
        r
    });
    let terminal = Rect::new(inner.x, inner.y, inner.w, (bottom - inner.y).max(m.px(40.0)));
    Layout { terminal, input: None, strip, banner }
}

/// The banner's sentence while `c` is not running: the name and "exited." or
/// "exited with code N.", the reason a session was lost, or why a start did not happen.
pub fn banner_text(c: &TermChat) -> Option<String> {
    // (Terminal in chat) the entry's shell: "The shell exited." (never its name: it is always "Terminal")
    let name = match super::is_shell(&c.agent) {
        true => "The shell".to_string(),
        false => ferrum_agent::policy::reveal(&c.name),
    };
    match &c.state {
        State::Exited(Some(code)) if *code != 0 => Some(format!("{name} exited with code {code}.")),
        State::Exited(_) => Some(format!("{name} exited.")),
        State::Lost(why) => Some(why.clone()),
        State::Ended => c.error.as_deref().map(ferrum_agent::policy::reveal),
        _ => None,
    }
}

/// The line in the banner's slot: [`banner_text`], or, over a kept screen, the line of a start that
/// waits for the folder's snapshot (no buttons then).
fn banner_line(wb: &Workbench, c: &TermChat) -> Option<String> {
    // (or the line of a start that resolves its program)
    banner_text(c).or_else(|| c.surface.as_ref().and(super::start_line(wb, &c.id)).map(str::to_string))
}

/// A past chat's page: its first line, the line where the buttons are
/// not (the feature off, the agent gone from the settings, why the last start did not happen),
/// whether Start Again and Continue are offered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub head: String,
    pub note: Option<String>,
    pub buttons: bool,
    pub cont: bool,
}

/// The page of `c`, when it is a past chat with no program.
pub fn page(wb: &Workbench, c: &TermChat) -> Option<Page> {
    let head = c.past.clone()?;
    if c.surface.is_some() {
        return None;
    }
    let configured = agent_of(wb, &c.agent);
    // the fixed Terminal entry is always there (it has no definition and no Continue)
    let entry = super::is_shell(&c.agent);
    let (note, buttons) = if !super::on(wb) {
        // the feature off (Agents on): one line where the buttons would be
        (Some(crate::features::terminal_agents_off_text(wb).to_string()), false)
    } else if configured.is_none() && !entry {
        (Some(GONE_TEXT.to_string()), false)
    } else if let Some(line) = super::start_line(wb, &c.id) {
        // Start Again or Continue waits for the folder's snapshot: its line
        // stands where the buttons were
        // (or the program's resolution)
        (Some(line.to_string()), false)
    } else {
        (c.error.as_deref().map(ferrum_agent::policy::reveal), matches!(c.state, State::Ended | State::Exited(_) | State::Lost(_)))
    };
    let cont = buttons && configured.is_some_and(|a| a.resume_args.as_ref().is_some_and(|r| !r.is_empty()));
    Some(Page { head, note, buttons, cont })
}

/// Does `c` show Start Again (and Continue) now: its banner, or its past page's buttons?
fn buttons_of(wb: &Workbench, c: &TermChat) -> (bool, bool) {
    let has_continue = agent_of(wb, &c.agent).is_some_and(|a| a.resume_args.as_ref().is_some_and(|r| !r.is_empty()));
    match c.past.is_some() {
        true => page(wb, c).map_or((false, false), |p| (p.buttons, p.cont)),
        false => (banner_text(c).is_some(), has_continue),
    }
}

/// What the pointer is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    StartAgain,
    Continue,
    LearnMore,
}

/// The keyboard focus inside the body (a header button's focus is the chat view's own).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Terminal,
    /// A banner button: 0 Start Again, 1 Continue.
    Banner(usize),
}

/// What the chat view does with an event after [`Ui::event`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Out {
    /// Taken here.
    Handled,
    /// Not for the body: the chat view goes on (its header buttons, the hover).
    Pass,
    /// Tab went past the banner's last button (or Shift+Tab before the first): the keyboard goes to
    /// the first (last) header button.
    ToHeader { first: bool },
}

/// What the chat view keeps for the terminal body between frames.
pub struct Ui {
    focus: Focus,
    /// A focus move was made after the banner appeared: only then Enter and Space press a button.
    armed: bool,
    /// The banner as last painted (chat, state, start): a different one resets the focus and the
    /// arming, so the keys of the moment the program exited start nothing.
    banner_key: Option<(String, String, i64)>,
    /// When (workbench clock) the banner of `banner_key` was first painted: its input guard runs
    /// from then.
    banner_at: Option<Duration>,
    /// The banner button a press (after the guard) landed on: its release on the same button
    /// presses it.
    pressed: Option<Hit>,
    hover: Option<Hit>,
    style: StyleCache,
    /// The palette was given to this program's terminal (chat, start, style epoch).
    palette_key: Option<(String, i64, u64)>,
    layout: Option<Layout>,
    geo: SurfaceGeo,
    learn_more: Rect,
    start_again: Rect,
    cont: Rect,
    /// The strip's whole text as last painted (the entry's differs from a definition's).
    strip_text: &'static str,
    /// The strip's text was cut: its tooltip says all of it.
    strip_cut: bool,
    ring: bool,
    /// The dump of the last paint (`/chat/terminal`).
    pub dump: Value,
}

impl Default for Ui {
    fn default() -> Ui {
        Ui::new()
    }
}

impl Ui {
    pub fn new() -> Ui {
        Ui {
            focus: Focus::Terminal,
            armed: false,
            banner_key: None,
            banner_at: None,
            pressed: None,
            hover: None,
            style: StyleCache::new(),
            palette_key: None,
            layout: None,
            geo: SurfaceGeo::default(),
            learn_more: Rect::ZERO,
            start_again: Rect::ZERO,
            cont: Rect::ZERO,
            strip_text: STRIP_TEXT,
            strip_cut: false,
            ring: false,
            dump: Value::Null,
        }
    }

    /// Does the terminal itself (not a banner button) have the keyboard? The context keys
    /// `chatTerminalFocus` and `terminalFocus` follow this while the chat view is focused.
    pub fn terminal_focused(&self) -> bool {
        self.focus == Focus::Terminal
    }

    /// Has the input guard of the banner shown for `chat` passed (it was painted `INPUT_GUARD`
    /// ago, and the window came back at least that long ago)? Before that a Tab is no focus move
    /// and a click presses nothing.
    fn guard_passed(&self, wb: &Workbench, chat: &TermChat) -> bool {
        let now = wb.clock.now();
        let key = Some((chat.id.clone(), chat.state.name().to_string(), chat.started_ms));
        key == self.banner_key && self.banner_at.is_some_and(|t| now >= t + INPUT_GUARD) && now >= wb.window_focus_at + INPUT_GUARD
    }

    // ------------------------------------------------------------------ paint

    /// Paint the body into `body` (the chat view under its header). `focused`: the keyboard is in
    /// the body (the chat view has the focus and no header button holds it).
    pub fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, body: Rect, focused: bool) {
        let Some(chat) = shown(wb) else { return };
        let (id, started) = (chat.id.clone(), chat.started_ms);
        let name = ferrum_agent::policy::reveal(&chat.name);
        // a past chat: its page instead of a banner
        let page = page(wb, chat);
        let banner = if chat.past.is_some() { None } else { banner_line(wb, chat) };
        let (buttons_up, has_continue) = buttons_of(wb, chat);
        let (agent_id, state_name) = (chat.agent.clone(), chat.state.name().to_string());
        // the start waits for the folder's snapshot: its line in the body or the start resolves its program: its own line in the same places
        let status = super::start_line(wb, &id);
        // where the line was painted: the empty body, a past chat's page (in
        // place of its buttons) or the banner's slot over a kept screen; the dump says it only then
        let mut status_painted = false;
        let lay = layout(wb, body);
        // a banner that is new (or another chat's) starts unfocused and unarmed
        let key = buttons_up.then(|| (id.clone(), state_name.clone(), started));
        if key != self.banner_key {
            // (the guard of a new banner starts at its first paint)
            self.banner_at = key.as_ref().map(|_| wb.clock.now());
            self.banner_key = key;
            self.focus = Focus::Terminal;
            self.armed = false;
            self.pressed = None;
        }
        if !buttons_up && self.focus != Focus::Terminal {
            self.focus = Focus::Terminal;
        }
        let term_focus = focused && self.focus == Focus::Terminal;
        let theme_changed = self.style.update(wb, cx);
        let m = wb.m;
        let th = wb.theme.clone();
        let (cw, ch) = (self.style.style.grid.cw, self.style.style.grid.ch);
        wb.agent.term.cell = (cw, ch);
        // what this program was last told about the focus (per chat, so a chat shown
        // again after another is told again)
        let told = wb.agent.term.chats.iter().find(|c| c.id == id).and_then(|c| c.focus_told);
        // the surface is out of the chat for the length of the paint
        let mut surface = wb.agent.term.chats.iter_mut().find(|c| c.id == id).and_then(|c| c.surface.take());
        let mut screen = Value::Null;
        let mut selection = Value::Null;
        self.ring = false;
        match surface.as_mut() {
            Some(s) => {
                if theme_changed || self.palette_key.as_ref() != Some(&(id.clone(), started, self.style.style.grid.epoch)) {
                    s.term.set_palette(self.style.style.grid.pal.clone());
                    self.palette_key = Some((id.clone(), started, self.style.style.grid.epoch));
                }
                self.geo = s.paint(wb, scene, cx, lay.terminal, &self.style.style, term_focus, true);
                // the size follows the body (debounced while it keeps changing; a chat that is
                // not shown is sized when it is shown, here)
                // (a size already waiting is not pushed back by every frame: the timer is armed for it)
                // (m-B) a program that exited or was stopped is told nothing: no
                // size (no SIGWINCH) and no focus report; its kept screen keeps its size
                let want = (((self.geo.grid.w / self.geo.cw).floor() as u16).max(2), ((self.geo.grid.h / self.geo.ch).floor() as u16).max(1));
                let now = Instant::now();
                if !s.exited && s.pending.is_none_or(|(d, _)| d != want) && s.fit(&self.geo, now).is_some() {
                    wb.timers.request(cx, crate::terminal::surface::RESIZE_DEBOUNCE + Duration::from_millis(5), TIMER_RESIZE);
                } else if !s.exited
                    && let Some((dims, due)) = s.pending
                {
                    // a size that waited while this chat was not shown (its timer
                    // fired then and found no chat shown): applied now when due, else its timer is
                    // armed again (never pushed back: the same deadline)
                    if now >= due {
                        s.apply_resize(dims, self.geo.cw, self.geo.ch);
                    } else if !wb.timers.list.iter().any(|t| t.1 == TIMER_RESIZE) {
                        wb.timers.request(cx, due.saturating_duration_since(now) + Duration::from_millis(5), TIMER_RESIZE);
                    }
                }
                if told != Some(term_focus) && !s.exited {
                    s.term.focus(term_focus);
                    if let Some(c) = wb.agent.term.chats.iter_mut().find(|c| c.id == id) {
                        c.focus_told = Some(term_focus);
                    }
                }
                if wb.commands.test_mode {
                    screen = Value::String(s.screen_text());
                    if s.term.has_selection() {
                        selection = s.dump()["selection"].clone();
                    }
                }
            }
            None if page.is_some() => {
                // a past chat: its page on the view's own background (painted below)
                self.geo = SurfaceGeo { rect: lay.terminal, grid: lay.terminal, track: Rect::ZERO, cw, ch };
                screen = if wb.commands.test_mode { Value::String(String::new()) } else { Value::Null };
            }
            None => {
                // no program yet (the question is up) or none any more: the terminal's own colour, empty
                scene.fill_rect(lay.terminal, ferrum_gfx::Color::from_u8(self.style.style.grid.pal.bg));
                if let Some(t) = status {
                    let pad = m.px(12.0);
                    let l = crate::view_kit::ellipsize(cx, t, FontId::UI, m.ui, (lay.terminal.w - pad * 2.0).max(m.px(20.0)), th.desc_fg);
                    scene.draw_text_line(&l, Point::new(lay.terminal.x + pad, lay.terminal.y + pad), m.px(24.0));
                    status_painted = true;
                }
                self.geo = SurfaceGeo { rect: lay.terminal, grid: lay.terminal, track: Rect::ZERO, cw, ch };
                screen = if wb.commands.test_mode { Value::String(String::new()) } else { Value::Null };
            }
        }
        if let Some(c) = wb.agent.term.chats.iter_mut().find(|c| c.id == id) {
            c.surface = surface;
        }
        // the focused terminal of a definition's chat has the 2 px `focusBorder` ring, also while
        // its screen is empty (a past chat's page has no terminal to focus); the Terminal entry has
        // none: its cursor (a block while focused, hollow when not) shows where the keys go, as in
        // the terminal panel
        if term_focus && page.is_none() && !super::is_shell(&agent_id) {
            scene.border(lay.terminal, m.px(2.0), 0.0, th.focus_border);
            self.ring = true;
        }

        // ---- the banner
        self.start_again = Rect::ZERO;
        self.cont = Rect::ZERO;
        let mut banner_dump = Value::Null;
        if let (Some(r), Some(text)) = (lay.banner, banner.as_ref()) {
            let pad = m.px(12.0);
            scene.fill_rounded(r, m.px(8.0), th.surface_raised);
            scene.border(r, 1.0, m.px(8.0), th.popup_border);
            let bh = m.px(28.0);
            let by = r.y + (r.h - bh) * 0.5;
            let bw = |cx: &mut Cx, label: &str| cx.text().shape(label, FontId::UI, m.ui, th.fg).width() + m.px(24.0);
            // the wait line over a kept screen has no buttons
            let mut text_right = r.right() - pad;
            if buttons_up {
                let mut right = r.right() - pad;
                if has_continue {
                    let w = bw(cx, CONTINUE);
                    self.cont = Rect::new(right - w, by, w, bh);
                    right = self.cont.x - m.px(8.0);
                }
                let w = bw(cx, START_AGAIN);
                self.start_again = Rect::new(right - w, by, w, bh);
                text_right = self.start_again.x - m.px(12.0);
            }
            let text_w = (text_right - (r.x + pad)).max(m.px(20.0));
            let l = crate::view_kit::ellipsize(cx, text, FontId::UI, m.ui, text_w, if buttons_up { th.fg } else { th.desc_fg });
            scene.draw_text_line(&l, Point::new(r.x + pad, r.y), r.h);
            status_painted |= !buttons_up && status.is_some_and(|s| s == text.as_str());
            if buttons_up {
                let again_hot = self.hover == Some(Hit::StartAgain);
                crate::view_kit::paint_button(scene, cx, &th, &m, self.start_again, START_AGAIN, again_hot, true);
                if self.focus == Focus::Banner(0) && focused {
                    crate::view_kit::focus_ring(scene, &th, &m, self.start_again, m.px(8.0));
                }
            }
            if buttons_up && has_continue {
                crate::view_kit::paint_secondary_button(scene, cx, &th, &m, self.cont, CONTINUE, self.hover == Some(Hit::Continue));
                if self.focus == Focus::Banner(1) && focused {
                    crate::view_kit::focus_ring(scene, &th, &m, self.cont, m.px(8.0));
                }
            }
            banner_dump = json!({
                "text": text,
                "rect": crate::script::rect_json(r),
                "startAgain": buttons_up.then(|| crate::script::rect_json(self.start_again)),
                "continue": (buttons_up && has_continue).then(|| crate::script::rect_json(self.cont)),
                "focus": match self.focus { Focus::Banner(0) => json!("startAgain"), Focus::Banner(_) => json!("continue"), Focus::Terminal => Value::Null },
            });
        }

        // ---- a past chat's page: its first line, the sentence, then the buttons or the
        // one line where they would be
        let mut page_dump = Value::Null;
        if let Some(p) = page.as_ref() {
            let pad = m.px(12.0);
            let (x, w) = (lay.terminal.x + pad, (lay.terminal.w - pad * 2.0).max(m.px(20.0)));
            let line_h = m.px(24.0);
            let mut y = lay.terminal.y + pad;
            let mut lines = vec![p.head.clone(), PAST_TEXT.to_string()];
            let head = crate::view_kit::ellipsize(cx, &p.head, crate::workbench::UI_SEMIBOLD, m.ui, w, th.fg);
            scene.draw_text_line(&head, Point::new(x, y), line_h);
            y += line_h;
            let said = crate::view_kit::ellipsize(cx, PAST_TEXT, FontId::UI, m.ui, w, th.desc_fg);
            scene.draw_text_line(&said, Point::new(x, y), line_h);
            y += line_h;
            if let Some(n) = &p.note {
                // the wait line in place of the buttons
                let waits = status.is_some_and(|s| s == n.as_str());
                let l = crate::view_kit::ellipsize(cx, n, FontId::UI, m.ui, w, if waits { th.desc_fg } else { th.fg });
                scene.draw_text_line(&l, Point::new(x, y), line_h);
                status_painted |= waits;
                y += line_h;
                lines.push(n.clone());
            }
            if p.buttons {
                y += m.px(8.0);
                let bh = m.px(28.0);
                let bw = |cx: &mut Cx, label: &str| cx.text().shape(label, FontId::UI, m.ui, th.fg).width() + m.px(24.0);
                let w0 = bw(cx, START_AGAIN);
                self.start_again = Rect::new(x, y, w0, bh);
                crate::view_kit::paint_button(scene, cx, &th, &m, self.start_again, START_AGAIN, self.hover == Some(Hit::StartAgain), true);
                if self.focus == Focus::Banner(0) && focused {
                    crate::view_kit::focus_ring(scene, &th, &m, self.start_again, m.px(8.0));
                }
                if p.cont {
                    let w1 = bw(cx, CONTINUE);
                    self.cont = Rect::new(self.start_again.right() + m.px(8.0), y, w1, bh);
                    crate::view_kit::paint_secondary_button(scene, cx, &th, &m, self.cont, CONTINUE, self.hover == Some(Hit::Continue));
                    if self.focus == Focus::Banner(1) && focused {
                        crate::view_kit::focus_ring(scene, &th, &m, self.cont, m.px(8.0));
                    }
                }
            }
            page_dump = json!({
                "lines": lines,
                "note": p.note,
                "startAgain": p.buttons.then(|| crate::script::rect_json(self.start_again)),
                "continue": p.cont.then(|| crate::script::rect_json(self.cont)),
                "focus": match self.focus { Focus::Banner(0) => json!("startAgain"), Focus::Banner(_) => json!("continue"), Focus::Terminal => Value::Null },
            });
        }

        // ---- the strip: the terminal mark, the name, the statement, "Learn more"
        let mark = crate::mark::mark_for(&agent_id, Some(&name), agent_of(wb, &agent_id).map(|a| (a.name.as_str(), a.icon)));
        let sr = lay.strip;
        let ms = m.px(crate::mark::SIZE);
        let mark_r = Rect::new(sr.x, sr.y + (sr.h - ms) * 0.5, ms, ms);
        crate::mark::paint(scene, cx, &th, &m, mark_r, &mark, &agent_id);
        let mut x = mark_r.right() + m.px(8.0);
        let fs = m.ui_small;
        let learn = cx.text().shape(LEARN_MORE, FontId::UI, fs, th.link_fg);
        let learn_r = Rect::new(sr.right() - learn.width(), sr.y, learn.width(), sr.h);
        // the entry's strip starts with its own name ("Terminal · ..."): no second name before it
        let entry = super::is_shell(&agent_id);
        // a row of an old definition in a build without them cannot start: its strip keeps only the link
        // (to the entry's page), never the words about a program the user named
        let strip_text = if entry { SHELL_STRIP_TEXT } else if super::old_definitions_on(wb) { STRIP_TEXT } else { LEARN_MORE };
        if !entry {
            let name_l = cx.text().shape(&name, FontId::UI_SEMIBOLD, fs, th.fg);
            scene.draw_text_line(&name_l, Point::new(x, sr.y), sr.h);
            x += name_l.width() + m.px(8.0);
        }
        let body_text = strip_text.strip_suffix(LEARN_MORE).unwrap_or(strip_text).trim_end();
        let room = (learn_r.x - m.px(8.0) - x).max(0.0);
        let full = cx.text().shape(body_text, FontId::UI, fs, th.desc_fg);
        self.strip_cut = full.width() > room;
        self.strip_text = strip_text;
        if room > m.px(24.0) {
            let l = crate::view_kit::ellipsize(cx, body_text, FontId::UI, fs, room, th.desc_fg);
            scene.draw_text_line(&l, Point::new(x, sr.y), sr.h);
        }
        scene.draw_text_line(&learn, Point::new(learn_r.x, sr.y), sr.h);
        if self.hover == Some(Hit::LearnMore) {
            scene.fill_rect(Rect::new(learn_r.x, learn_r.bottom() - m.px(6.0), learn_r.w, 1.0), th.link_fg);
        }
        self.learn_more = learn_r;
        self.layout = Some(lay);
        self.dump = json!({
            "rect": crate::script::rect_json(lay.terminal),
            "grid": crate::script::rect_json(self.geo.grid),
            "focused": term_focus,
            "ring": self.ring,
            "strip": {
                "text": strip_text,
                "name": name,
                "learnMore": crate::script::rect_json(learn_r),
                "mark": crate::mark::json(&mark, Some(mark_r), &th),
            },
            "banner": banner_dump,
            "status": status.filter(|_| status_painted),
            "page": page_dump,
            "input": Value::Null,
            "screen": screen,
            "selection": selection,
        });
    }

    // ------------------------------------------------------------------ events

    /// An event for the body. `keys_here`: no header button of the chat view holds the keyboard.
    pub fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, keys_here: bool) -> Out {
        let Some(chat) = shown(wb) else { return Out::Pass };
        let id = chat.id.clone();
        // a past chat's page has its buttons where a banner has them
        let (banner, has_continue) = buttons_of(wb, chat);
        let guard_passed = banner && self.guard_passed(wb, chat);
        match ev {
            Event::KeyDown { key, mods, .. } => {
                if !keys_here {
                    return Out::Pass;
                }
                if key.is_modifier() {
                    return Out::Handled;
                }
                self.key(wb, cx, &id, (banner, guard_passed), has_continue, *key, *mods, ev)
            }
            Event::TextInput(_) => {
                if !keys_here {
                    return Out::Pass;
                }
                // text typed while the program is gone is dropped
                if !banner && self.focus == Focus::Terminal {
                    self.send(wb, cx, &id, ev);
                }
                Out::Handled
            }
            Event::MouseMove { pos, .. } => {
                let hit = self.hit(*pos, banner, has_continue);
                if hit != self.hover {
                    self.hover = hit;
                    cx.request_redraw();
                }
                if self.pointer_active(wb, &id, *pos) {
                    self.pointer(wb, cx, &id, ev);
                    return Out::Handled;
                }
                Self::with_surface(wb, &id, |_, s| s.link_left(cx));
                Out::Pass
            }
            Event::MouseDown { button, pos, .. } => {
                self.pressed = None;
                if let Some(hit) = self.hit(*pos, banner, has_continue)
                    && *button == MouseButton::Left
                {
                    // a press on a banner button presses nothing yet: its release on
                    // the same button does, and only after the banner's guard (a click aimed at
                    // the terminal as the banner appeared, or the one that brought the window
                    // back, starts nothing)
                    match hit {
                        Hit::StartAgain | Hit::Continue if guard_passed => self.pressed = Some(hit),
                        Hit::StartAgain | Hit::Continue => {}
                        Hit::LearnMore => super::learn_more(wb, cx),
                    }
                    return Out::Handled;
                }
                let in_banner = self.layout.and_then(|l| l.banner).is_some_and(|b| b.contains(*pos));
                if in_banner && banner {
                    // the banner itself: a focus move that arms its buttons (after its guard)
                    if guard_passed {
                        self.focus = Focus::Banner(0);
                        self.armed = true;
                        cx.request_redraw();
                    }
                    return Out::Handled;
                }
                let in_term = self.layout.is_some_and(|l| l.terminal.contains(*pos));
                if !in_term {
                    return Out::Pass;
                }
                self.focus = Focus::Terminal;
                // a click in the terminal ends the chat's waiting episode
                super::signals::clear_waiting(wb, &id);
                if *button == MouseButton::Right {
                    wb.open_context_menu(*pos, vec![MenuEntry::item("Copy", "workbench.action.terminal.copySelection"), MenuEntry::item("Paste", "workbench.action.terminal.paste"), MenuEntry::Separator, MenuEntry::item("Select All", "workbench.action.terminal.selectAll")]);
                } else {
                    self.pointer(wb, cx, &id, ev);
                }
                cx.request_redraw();
                Out::Handled
            }
            Event::MouseUp { button, pos, .. } => {
                if let Some(p) = self.pressed.take() {
                    // the release of a press on a banner button: on the same button, it presses it
                    if *button == MouseButton::Left && guard_passed && self.hit(*pos, banner, has_continue) == Some(p) {
                        self.press(wb, cx, &id, if p == Hit::Continue { 1 } else { 0 }, false);
                    }
                    return Out::Handled;
                }
                // a release that ends a selection or a reported press also outside the terminal
                if self.pointer_active(wb, &id, *pos) {
                    self.pointer(wb, cx, &id, ev);
                    return Out::Handled;
                }
                Out::Pass
            }
            Event::Scroll { pos, .. } => {
                if self.layout.is_some_and(|l| l.terminal.contains(*pos)) {
                    self.pointer(wb, cx, &id, ev);
                    cx.request_redraw();
                    return Out::Handled;
                }
                Out::Pass
            }
            _ => Out::Pass,
        }
    }

    /// A key press: to the program, or (while the program is gone) to the banner.
    #[allow(clippy::too_many_arguments)]
    fn key(&mut self, wb: &mut Workbench, cx: &mut Cx, id: &str, (banner, guard_passed): (bool, bool), has_continue: bool, key: Key, mods: Modifiers, ev: &Event) -> Out {
        if !banner {
            if self.focus != Focus::Terminal {
                self.focus = Focus::Terminal;
            }
            self.send(wb, cx, id, ev);
            return Out::Handled;
        }
        // (m-A) a held key moves no focus and presses no button: as in a dialog
        if matches!(ev, Event::KeyDown { repeat: true, .. }) {
            return Out::Handled;
        }
        let buttons = if has_continue { 2 } else { 1 };
        match (self.focus, key) {
            // a key for the program that just exited: dropped, but Tab is the focus move that arms the buttons
            // (only after the banner's guard; before it, a Tab or Shift+Tab is a key
            // typed for the program, dropped like the others)
            (Focus::Terminal, Key::Tab) if !mods.ctrl && !mods.alt && !mods.shift && guard_passed => {
                self.focus = Focus::Banner(0);
                self.armed = true;
                cx.request_redraw();
            }
            (Focus::Terminal, Key::Tab) if mods.shift && !mods.ctrl && !mods.alt && guard_passed => return Out::ToHeader { first: false },
            (Focus::Terminal, _) => {}
            // (m-A) a focus move or a press on an armed button also waits for the guard: the
            // window's return restarts it, so a key pressed as the window comes back does nothing
            (Focus::Banner(_), Key::Tab | Key::Enter | Key::Space) if !guard_passed => {}
            (Focus::Banner(i), Key::Tab) if !mods.ctrl && !mods.alt => {
                let next = if mods.shift { i.checked_sub(1) } else { (i + 1 < buttons).then_some(i + 1) };
                match next {
                    Some(n) => self.focus = Focus::Banner(n),
                    None if mods.shift => self.focus = Focus::Terminal,
                    None => {
                        self.focus = Focus::Terminal;
                        return Out::ToHeader { first: true };
                    }
                }
                self.armed = true;
                cx.request_redraw();
            }
            (Focus::Banner(i), Key::Left) if i > 0 => {
                self.focus = Focus::Banner(i - 1);
                cx.request_redraw();
            }
            (Focus::Banner(i), Key::Right) if i + 1 < buttons => {
                self.focus = Focus::Banner(i + 1);
                cx.request_redraw();
            }
            (Focus::Banner(i), Key::Enter | Key::Space) => {
                // only after a focus move made since the banner appeared
                if self.armed {
                    self.press(wb, cx, id, i, true);
                }
            }
            (Focus::Banner(_), Key::Escape) => {
                self.focus = Focus::Terminal;
                cx.request_redraw();
            }
            _ => {}
        }
        Out::Handled
    }

    /// A banner button is pressed: Start Again (0) or Continue (1).
    fn press(&mut self, wb: &mut Workbench, cx: &mut Cx, id: &str, which: usize, keyboard: bool) {
        self.focus = Focus::Terminal;
        self.armed = false;
        // (Terminal in chat, Windows) the question opens at the button that was pressed
        let at = if which == 1 { self.cont } else { self.start_again };
        super::start_again_at(wb, cx, &json!({"chat": id, "continue": which == 1}), Some(at).filter(|r| r.w > 0.0), keyboard);
        cx.request_redraw();
    }

    fn hit(&self, pos: Point, banner: bool, has_continue: bool) -> Option<Hit> {
        if banner && self.start_again.contains(pos) {
            return Some(Hit::StartAgain);
        }
        if banner && has_continue && self.cont.contains(pos) {
            return Some(Hit::Continue);
        }
        self.learn_more.contains(pos).then_some(Hit::LearnMore)
    }

    /// Is a pointer event at `pos` for the terminal (inside it, or while a selection, a reported
    /// press or the scrollbar drags)?
    fn pointer_active(&self, wb: &Workbench, id: &str, pos: Point) -> bool {
        if self.layout.is_some_and(|l| l.terminal.contains(pos)) {
            return true;
        }
        wb.agent.term.chats.iter().find(|c| c.id == id).and_then(|c| c.surface.as_ref()).is_some_and(|s| s.selecting || s.reported.is_some() || s.scrollbar.is_dragging())
    }

    /// The chat's surface with the workbench (the surface is out of the chat meanwhile).
    fn with_surface<R>(wb: &mut Workbench, id: &str, f: impl FnOnce(&mut Workbench, &mut Surface) -> R) -> Option<R> {
        let mut s = wb.agent.term.chats.iter_mut().find(|c| c.id == id)?.surface.take()?;
        let r = f(wb, &mut s);
        if let Some(c) = wb.agent.term.chats.iter_mut().find(|c| c.id == id) {
            c.surface = Some(s);
        }
        Some(r)
    }

    /// A key press or typed text for the program (its surface refuses it once the program exited).
    fn send(&mut self, wb: &mut Workbench, cx: &mut Cx, id: &str, ev: &Event) {
        // a key typed in the chat ends its waiting episode
        super::signals::clear_waiting(wb, id);
        let style = self.style.style.clone();
        Self::with_surface(wb, id, |wb, s| s.key(wb, ev, cx, &style));
        cx.request_redraw();
    }

    fn pointer(&mut self, wb: &mut Workbench, cx: &mut Cx, id: &str, ev: &Event) {
        let (geo, style) = (self.geo, self.style.style.clone());
        Self::with_surface(wb, id, |wb, s| s.pointer(wb, ev, cx, &geo, &style));
    }

    /// The tooltip of the body: how to open the web address under the pointer, or the strip's
    /// whole text when it was cut.
    pub fn tooltip_at(&self, wb: &Workbench, pos: Point) -> Option<crate::tooltip::Target> {
        let link = shown_id(wb).and_then(|id| wb.agent.term.chats.iter().find(|c| c.id == id)).and_then(|c| c.surface.as_ref()).and_then(|s| s.link_tip(pos));
        if link.is_some() {
            return link;
        }
        let strip = self.layout?.strip;
        if self.strip_cut && strip.contains(pos) && !self.learn_more.contains(pos) {
            return Some(crate::tooltip::Target::new(strip, self.strip_text, crate::tooltip::Place::Above));
        }
        None
    }
}

/// The integrated terminal's commands that act on a focused terminal chat and
/// never on the panel then: Agent Mode lets them run while a chat terminal has the keyboard.
pub const CHAT_COMMANDS: &[&str] = &[
    "workbench.action.terminal.copySelection",
    "workbench.action.terminal.paste",
    "workbench.action.terminal.selectAll",
    "workbench.action.terminal.scrollToTop",
    "workbench.action.terminal.scrollToBottom",
    "workbench.action.terminal.scrollUp",
    "workbench.action.terminal.scrollDown",
    "workbench.action.terminal.scrollUpPage",
    "workbench.action.terminal.scrollDownPage",
];

/// A key a terminal chat's terminal always gives its program, whatever is bound to it elsewhere:
/// Ctrl+PageUp and Ctrl+PageDown (the panel's terminal tabs and the editors are not what the
/// user looks at).
pub fn program_key(ks: ferrum_gfx::Keystroke) -> bool {
    matches!(ks.key, Key::PageUp | Key::PageDown) && ks.mods.ctrl && !ks.mods.shift && !ks.mods.alt && !ks.mods.meta
}

/// The chat terminal has the keyboard (the context key `chatTerminalFocus`).
pub fn focused(wb: &Workbench) -> bool {
    wb.context().get("chatTerminalFocus")
}

/// Run `f` on the focused chat terminal's surface, for the commands of the integrated terminal
/// (copy, paste, select all, the scroll commands act on the focused terminal, panel or
/// chat). Returns false when no chat terminal has the focus (the panel's own handling goes on);
/// true when the chat's has it, also when there is nothing to act on (never the panel then).
pub fn act(wb: &mut Workbench, f: impl FnOnce(&mut Workbench, &mut Surface)) -> bool {
    if !focused(wb) {
        return false;
    }
    if let Some(id) = shown_id(wb).map(str::to_string) {
        Ui::with_surface(wb, &id, f);
    }
    true
}

/// Give chat `id`'s terminal the reply to something the user asked it for.
pub(super) fn reply(wb: &mut Workbench, cx: &mut Cx, id: &str, f: impl FnOnce(&mut Workbench, &mut Cx, &mut Surface)) {
    Ui::with_surface(wb, id, |wb, s| f(wb, cx, s));
}

/// The pending (debounced) resize of the shown chat's terminal is due: apply it. True when it was.
pub fn apply_pending_resize(wb: &mut Workbench) -> bool {
    let Some(id) = shown_id(wb).map(str::to_string) else { return false };
    let (cw, ch) = wb.agent.term.cell;
    let now = Instant::now();
    let Some(s) = wb.agent.term.chats.iter_mut().find(|c| c.id == id).and_then(|c| c.surface.as_mut()) else { return false };
    match s.pending {
        // (m-B) none for a program that exited or was stopped
        Some((dims, due)) if now >= due && cw > 0.0 && !s.exited => {
            s.apply_resize(dims, cw, ch);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(state: State, error: Option<&str>) -> TermChat {
        TermChat {
            id: "t-1".into(),
            agent: "term:g".into(),
            name: "Gem CLI (terminal agent)".into(),
            state,
            resumed: false,
            approved: None,
            shell: None, // the Terminal entry's shell
            shell_choice: None,
            asking: None, // the new field
            surface: None,
            title: None,
            // the chat's index entry and its past page
            folder_key: None,
            made_scratch: None, // a scratch folder made for the chat
            persisted_title: None,
            started_ms: 0,
            past: None,
            // the fields of the program's signals
            attention: None,
            notice: None,
            toasted: false,
            stopped: None,
            osc52_told: false,
            focus_told: None,
            error: error.map(str::to_string),
            child_path: None,
            remote: None, // the field of a remote start
            shell_job: None,
            job: None,
        }
    }

    /// The banner's sentences.
    #[test]
    fn the_banner_says_how_the_program_ended() {
        assert_eq!(banner_text(&chat(State::Exited(Some(0)), None)).as_deref(), Some("Gem CLI (terminal agent) exited."));
        assert_eq!(banner_text(&chat(State::Exited(None), None)).as_deref(), Some("Gem CLI (terminal agent) exited."));
        assert_eq!(banner_text(&chat(State::Exited(Some(3)), None)).as_deref(), Some("Gem CLI (terminal agent) exited with code 3."));
        assert_eq!(banner_text(&chat(State::Lost("[The terminal process is gone: x]".into()), None)).as_deref(), Some("[The terminal process is gone: x]"));
        assert_eq!(banner_text(&chat(State::Ended, Some("Not started: you chose Cancel."))).as_deref(), Some("Not started: you chose Cancel."));
        assert_eq!(banner_text(&chat(State::Running, None)), None);
        // (Terminal in chat) the entry's shell
        let mut entry = chat(State::Exited(Some(3)), None);
        entry.agent = ferrum_agent::terminal_agent::SHELL_ID.into();
        entry.name = "Terminal".into();
        assert_eq!(banner_text(&entry).as_deref(), Some("The shell exited with code 3."));
        entry.state = State::Exited(Some(0));
        assert_eq!(banner_text(&entry).as_deref(), Some("The shell exited."));
        entry.state = State::Exited(None);
        assert_eq!(banner_text(&entry).as_deref(), Some("The shell exited."));
        assert_eq!(banner_text(&chat(State::Confirming, None)), None);
    }

    /// The strip's whole text ends with the link and is fixed, word for word.
    #[test]
    fn the_strip_ends_with_its_link() {
        assert!(STRIP_TEXT.ends_with(LEARN_MORE));
        assert_eq!(STRIP_TEXT, "Terminal agent \u{b7} type in the terminal above \u{b7} Ferrum does not see or control what it does. Learn more");
        assert!(SHELL_STRIP_TEXT.ends_with(LEARN_MORE));
        assert_eq!(SHELL_STRIP_TEXT, "Terminal \u{b7} your own shell, with your rights. Ferrum does not see or control what runs here. Learn more");
    }
}

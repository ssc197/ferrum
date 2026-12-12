//! Event dispatch: modal > menus > quick input > overlays > keybindings > focused part.

use super::{Focus, Hit, TIMER_AUTOSCROLL, TIMER_TOAST, WbDrag, Workbench};
use crate::editor::find::{FindFocus, FindHit};
use crate::editor::{Drag, paint_style};
use crate::keymap::Resolution;
use crate::menu::{MenuEntry, PopupMenu};
use crate::modal::ModalOutcome;
use crate::notify::Level;
use crate::quick_input::{self, QuickOutcome};
use crate::tabs::TabHit;
use ferrum_gfx::{CursorIcon, Cx, Event, Key, MouseButton, Point};
use serde_json::Value;
use std::time::Duration;

impl Workbench {
    /// Entry point for every event from the app shell (windowed or scripted).
    pub fn handle_event(&mut self, ev: Event, cx: &mut Cx) {
        // A tooltip never survives input: keys, clicks, scrolling, a resize or the pointer
        // leaving end it (and cancel its timer).
        match &ev {
            Event::KeyDown { key, .. } if !key.is_modifier() => self.tooltip_hide(cx, true),
            Event::MouseDown { .. } | Event::Scroll { .. } | Event::TextInput(_) | Event::Resize(_) => self.tooltip_hide(cx, true),
            Event::MouseLeave | Event::Focus(_) => self.tooltip_reset(cx),
            _ => {}
        }
        match &ev {
            Event::MouseDown { pos, .. } => {
                self.mouse_down = true;
                self.pointer = Some(*pos);
            }
            Event::MouseUp { .. } => self.mouse_down = false,
            Event::MouseMove { pos, .. } => self.pointer = Some(*pos),
            _ => {}
        }
        match &ev {
            Event::Wake => {
                self.on_wake(cx);
                return;
            }
            // The collaboration popover holds keyboard focus while it is open.
            _ if self.modal.is_none() && self.quick.is_none() && crate::collab::ui::popover_event(self, &ev, cx) => {
                self.after_event(cx);
                return;
            }
            Event::Timer(id) => {
                self.on_timer(*id, cx);
                self.flush_doc_events();
                self.after_event(cx);
                return;
            }
            Event::Resize(s) => {
                self.size = *s;
                cx.request_redraw();
                return;
            }
            Event::ScaleChanged(_) => {
                cx.request_redraw();
                return;
            }
            Event::Focus(f) => {
                self.window_focused = *f;
                if *f {
                    // the click that brings the window back presses no
                    // terminal chat's banner button
                    self.window_focus_at = self.clock.now();
                }
                if !*f {
                    self.mouse_down = false;
                    self.clear_drag(cx);
                    // No timer while unfocused: the caret stays solid until focus returns.
                    self.timers.cancel(cx, super::TIMER_BLINK);
                    self.blink.on = true;
                }
                if *f {
                    // the user is back (from a browser sign-in): the chat's welcome checks again
                    crate::agent::welcome::window_focused(self);
                    // Re-reads of changed files that failed are tried again.
                    self.window_focused_files(cx);
                    if self.mode == crate::agent_mode::WindowMode::Agent {
                        crate::agent_mode::nav::window_focused(self);
                    }
                }
                if *f && let Some(m) = self.modal.as_mut() {
                    // The click that brings the window back (or the key typed right after)
                    // must not answer a dialog that appeared while the window was unfocused:
                    // the input guard starts over.
                    m.became_front(self.clock.now());
                }
                // VS Code: `onFocusChange` saves when the editor loses focus (the window
                // losing focus included), `onWindowChange` when the window does.
                if !*f && matches!(self.editor.auto_save.as_str(), "onFocusChange" | "onWindowChange") {
                    self.autosave(cx);
                }
                if !*f {
                    // Focus loss: journal what is pending now (the user may be about to
                    // close the lid); no timer stays armed.
                    self.journal.flush(&mut self.docs, false);
                    if self.journal.timer_armed {
                        self.timers.cancel(cx, super::TIMER_JOURNAL);
                        self.journal.timer_armed = false;
                    }
                }
                self.reset_blink(cx);
                cx.request_redraw();
                return;
            }
            Event::CloseRequested => {
                // Every event that skips the dialog is audited here: Wake / Timer / Resize /
                // ScaleChanged / Focus change no user-visible decision; a drop is refused
                // above; a close request while a dialog is up is refused too (Escape always
                // answers the dialog, then close again).
                if self.modal.is_some() {
                    self.notify(Level::Info, "Answer the dialog first, then close the window.");
                    cx.request_redraw();
                    return;
                }
                self.request_quit(cx);
                return;
            }
            Event::FilesDropped(paths) => {
                // A dialog is up: a drop must not open files or switch folders under it
                // (the dialog's answer would apply to a different state).
                if self.modal.is_some() {
                    self.notify(Level::Info, "Answer the dialog first; the dropped items were not opened.");
                    cx.request_redraw();
                    return;
                }
                // Dropped on the chat (where the pointer was last seen, or the chat input
                // has the focus): attached as context, like `@` (`agent::attach`).
                if crate::agent::chat::is_drop_target(self) {
                    crate::agent::chat::attach_dropped(self, paths.clone());
                    cx.request_redraw();
                    return;
                }
                // A dropped folder becomes the workspace (through the unsaved-changes
                // prompt); files open as editors.
                self.in_user_input = true;
                for p in paths.clone() {
                    if p.is_dir() {
                        self.request_open_folder(cx, &p, true);
                        break;
                    }
                    self.open_file(cx, &p, Default::default());
                }
                self.in_user_input = false;
                self.flush_doc_events();
                return;
            }
            Event::KeyDown { .. } | Event::MouseDown { .. } | Event::TextInput(_) => {
                self.reset_blink(cx);
                cx.request_redraw();
            }
            _ => {}
        }
        // A dialog opened while handling a key / button press / text was asked for by
        // the user; everything else (releases, moves, wakes, timers) is "background".
        let user = matches!(ev, Event::KeyDown { repeat: false, .. } | Event::MouseDown { .. } | Event::TextInput(_));
        let was = std::mem::replace(&mut self.in_user_input, user);
        // A key that edits or moves the caret in a followed group stops following.
        let follow = crate::collab::follow::input_snapshot(self, &ev);
        self.dispatch_input(&ev, cx);
        crate::collab::follow::after_input(self, follow, cx);
        self.in_user_input = was;
        if let Event::MouseMove { pos, .. } = &ev {
            self.tooltip_move(*pos, cx);
            crate::collab::presence::pointer_moved(self, *pos, cx);
        }
        self.flush_doc_events();
        self.after_event(cx);
    }

    /// Bookkeeping at the end of a background wake: like `after_event`, minus the parts
    /// that only make sense after a keystroke.
    pub(super) fn after_wake(&mut self, cx: &mut Cx) {
        self.after_event(cx);
    }

    /// Forget every drag in progress (selection / scrollbar / sash / tab drags) and stop the
    /// autoscroll timer. Called whenever the mouse-up that would end the drag can no longer
    /// reach us: a dialog or menu took input, focus left the window, the pointer left with no
    /// button down.
    pub fn clear_drag(&mut self, cx: &mut Cx) {
        self.drag = None;
        for g in &mut self.groups {
            for tv in g.tabs.iter_mut().filter_map(|t| t.view_mut()) {
                tv.drag = None;
                tv.drag_pos = None;
                tv.vbar.mouse_up();
                tv.hbar.mouse_up();
            }
        }
        self.timers.cancel(cx, TIMER_AUTOSCROLL);
    }

    fn after_event(&mut self, cx: &mut Cx) {
        crate::lsp::nav::observe(self);
        crate::lsp::after_event(self, cx);
        // Shared documents send what this turn changed.
        crate::collab::end_of_turn(self, cx);
        self.flush_doc_events();
        // The dialog on screen is about a document that was closed meanwhile: cancel it.
        if self.modal.as_ref().is_some_and(|m| m.doc.is_some_and(|d| self.docs.get(d).is_none())) {
            if let Some(mut m) = self.modal.take() {
                log::info!("dropping dialog for a closed document: {}", m.message);
                let cancel = m.cancel;
                self.next_modal(cx);
                if let Some(cb) = m.take_callback() {
                    cb(self, cx, cancel);
                }
            }
            cx.request_redraw();
        }
        self.clear_drag_if_blocked(cx);
        // Operations requested by this input (a dialog answer, a command) start now.
        if self.docs.any_lane() || !self.moves.is_empty() {
            self.pump_lanes(cx);
        }
        // A quit / close-all "Save All" waiting for a dialog or prompt to be answered.
        self.continue_batch(cx);
        if self.autosave_pending {
            self.autosave_pending = false;
            let d = Duration::from_millis(self.editor.auto_save_delay);
            self.timers.request(cx, d, super::TIMER_AUTOSAVE);
        }
        if self.journal.wants_timer() {
            // One coalescing deadline after the first unjournaled edit.
            self.journal.timer_armed = true;
            let d = self.journal.cfg.interval;
            self.timers.request(cx, d, super::TIMER_JOURNAL);
        }
        if !self.toasts.list.is_empty() && !cx.has_timer(TIMER_TOAST)
            && let Some(next) = self.toasts.expire(std::time::Instant::now()) {
                self.timers.request(cx, next + Duration::from_millis(20), TIMER_TOAST);
            }
        // Every toast is gone (cleared, dismissed): no expiry timer left to repaint for.
        if self.toasts.list.is_empty() && cx.has_timer(TIMER_TOAST) {
            self.timers.cancel(cx, TIMER_TOAST);
        }
        self.kick_scroll_animation(cx);
    }

    /// Where toasts are laid out (the area above the status bar).
    pub fn toast_area(&self) -> ferrum_gfx::Rect {
        ferrum_gfx::Rect::new(0.0, 0.0, self.size.w, self.layout.status.y)
    }

    /// The pointer moved to `pos` (`None`: left the window): the toast button or close cross
    /// under it takes the hover state and the hand. A frame is asked for only when what is
    /// hovered changes; the move itself does not repaint.
    fn toast_hover(&mut self, pos: Option<ferrum_gfx::Point>, cx: &mut Cx) {
        if self.toasts.list.is_empty() && self.toasts.hover.is_none() {
            return;
        }
        let hit = pos.and_then(|p| self.toasts.hit_at(self.toast_area(), &self.m, p));
        if self.toasts.set_hover(hit) {
            cx.set_cursor(if hit.is_some() { CursorIcon::Pointer } else { CursorIcon::Default });
            cx.request_redraw();
        }
    }

    /// A mouse press at `pos` on a toast: close button, an action button (dismisses the
    /// toast, then runs the command) or the toast body (swallowed). Returns whether it hit.
    pub fn press_toast(&mut self, cx: &mut Cx, pos: ferrum_gfx::Point) -> bool {
        if self.toasts.list.is_empty() {
            return false;
        }
        let area = self.toast_area();
        let m = self.m;
        self.toasts.prepare(cx, area, &m);
        let boxes = self.toasts.layout(area, &m);
        let Some(b) = boxes.iter().find(|b| b.rect.contains(pos)) else {
            self.toasts.focused = None;
            return false;
        };
        if b.close.contains(pos) {
            self.toasts.dismiss(b.id);
            cx.request_redraw();
            return true;
        }
        if b.show_more.is_some_and(|r| r.contains(pos)) {
            self.toasts.toggle_expanded(b.id);
            cx.request_redraw();
            return true;
        }
        if let Some((_, i)) = b.buttons.iter().find(|(r, _)| r.contains(pos)) {
            let action = self.toasts.list.iter().find(|t| t.id == b.id).and_then(|t| t.actions.get(*i)).cloned();
            self.toasts.dismiss(b.id);
            cx.request_redraw();
            if let Some(a) = action {
                self.run_command(cx, &a.command, &a.args);
            }
        }
        true
    }

    /// A key while a toast has keyboard focus: Enter shows more (or less), Up / Down move
    /// between toasts, Escape gives focus back. Any other key leaves the toasts and goes on.
    fn toast_key(&mut self, ev: &Event, cx: &mut Cx) -> bool {
        let Event::KeyDown { key, mods, .. } = ev else { return false };
        if key.is_modifier() {
            return false;
        }
        let Some(id) = self.toasts.focused else { return false };
        let order = self.toasts.focusable();
        let at = order.iter().position(|t| *t == id);
        let plain = !mods.ctrl && !mods.alt && !mods.meta && !mods.shift;
        match key {
            Key::Enter if plain => {
                self.toasts.toggle_expanded(id);
            }
            Key::Up if plain => {
                if let Some(n) = at.and_then(|a| order.get(a + 1)) {
                    self.toasts.focused = Some(*n);
                }
            }
            Key::Down if plain => {
                if let Some(n) = at.and_then(|a| a.checked_sub(1)).and_then(|a| order.get(a)) {
                    self.toasts.focused = Some(*n);
                }
            }
            Key::Escape => self.toasts.focused = None,
            _ => {
                self.toasts.focused = None;
                cx.request_redraw();
                return false;
            }
        }
        cx.request_redraw();
        true
    }

    /// Any drag in progress (workbench sash / tab drag or an editor selection / scrollbar drag).
    pub fn any_drag(&self) -> bool {
        self.drag.is_some()
            || self.groups.iter().any(|g| g.tabs.iter().filter_map(|t| t.view()).any(|v| v.drag.is_some() || v.drag_pos.is_some()))
    }

    /// A dialog / menu / quick input took input: it gets the mouse-up that would end a drag,
    /// so forget the drag now (also when the dialog appeared during a background wake).
    fn clear_drag_if_blocked(&mut self, cx: &mut Cx) {
        if (self.modal.is_some() || self.menu_open.is_some() || self.context_menu.is_some() || self.dropdown.is_some() || self.quick.is_some()) && self.any_drag() {
            self.clear_drag(cx);
        }
    }

    /// Show the next queued dialog, dropping those whose document was closed meanwhile
    /// (their callback runs with the cancel choice).
    /// The front dialog was answered with its button `i`: it closes, the next queued one (if
    /// any) shows, and its callback runs (a dialog the callback opens queues behind).
    pub fn choose_modal(&mut self, cx: &mut Cx, i: usize) {
        let Some(cb) = self.modal.as_mut().map(|m| m.take_callback()) else { return };
        self.modal = None;
        self.next_modal(cx);
        if let Some(cb) = cb {
            cb(self, cx, i);
        }
    }

    /// [`Workbench::choose_modal`] as the input event that answers a dialog does it: with
    /// the bookkeeping that follows every input event (the lanes go on).
    pub fn answer_modal(&mut self, cx: &mut Cx, i: usize) {
        self.choose_modal(cx, i);
        self.flush_doc_events();
        self.after_event(cx);
    }

    pub(crate) fn next_modal(&mut self, cx: &mut Cx) {
        while let Some(mut m) = self.modal_queue.pop_front() {
            if m.doc.is_some_and(|d| self.docs.get(d).is_none()) {
                log::info!("dropping dialog for a closed document: {}", m.message);
                let cancel = m.cancel;
                if let Some(cb) = m.take_callback() {
                    cb(self, cx, cancel);
                }
                continue;
            }
            if self.modal.is_none() {
                self.set_front_modal(m);
            } else {
                // A callback above opened a dialog: this one waits behind it.
                self.modal_queue.push_front(m);
            }
            return;
        }
    }

    fn dispatch_input(&mut self, ev: &Event, cx: &mut Cx) {
        self.clear_drag_if_blocked(cx);
        // Quitting (the user decided; a write is landing): no input reaches
        // the editors — only a dialog of the quit itself (Wait / Quit Anyway) is answered.
        if self.quitting() && self.modal.is_none() {
            cx.request_redraw();
            return;
        }
        match ev {
            Event::MouseMove { pos, .. } => self.toast_hover(Some(*pos), cx),
            Event::MouseLeave => self.toast_hover(None, cx),
            _ => {}
        }
        // An overlay on top of the welcome page: nothing under it is hovered (the overlay takes the
        // pointer, so no move would end it), and the hand goes with it.
        if super::welcome::hover_is_page(self.hover) && super::welcome::covered(self) {
            self.hover = None;
            cx.set_cursor(CursorIcon::Default);
            cx.request_redraw();
        }
        // 1. Modal dialog captures everything.
        let now = self.clock.now();
        if let Some(m) = self.modal.as_mut() {
            if let ModalOutcome::Chosen(i) = m.event(ev, now) {
                self.choose_modal(cx, i);
            }
            cx.request_redraw();
            return;
        }
        // 1b. The first-run page takes every input.
        if self.am.first_run.is_some() && crate::agent_mode::firstrun::event(self, ev, cx) {
            return;
        }
        // 2. Menus.
        if self.handle_menus(ev, cx) {
            // a pointer move asks for a frame itself, only when the menu's highlight changed
            if !matches!(ev, Event::MouseMove { .. }) {
                cx.request_redraw();
            }
            return;
        }
        // 2b. The anchored dropdown of a composer control (it gives way to any other overlay).
        if self.dropdown.is_some() && (self.modal.is_some() || self.menu_open.is_some() || self.context_menu.is_some() || self.quick.is_some()) {
            self.dropdown = None;
        }
        if self.dropdown.is_some() && crate::dropdown::event(self, ev, cx) {
            // a pointer move asks for a frame itself, only when the highlighted row changed
            if !matches!(ev, Event::MouseMove { .. }) {
                cx.request_redraw();
            }
            return;
        }
        // 3. Quick input.
        if self.quick.is_some() && self.handle_quick(ev, cx) {
            return;
        }
        // 3b. Toasts with keyboard focus (`notifications.focusToasts`).
        if self.toasts.focused.is_some() && self.toast_key(ev, cx) {
            return;
        }
        // 3c. The title bar, activity bar or status bar with the keyboard focus.
        if self.chrome_focus.is_some() && super::chrome_focus::key(self, ev, cx) {
            return;
        }
        // 4. Keys.
        match ev {
            Event::KeyDown { key, mods, text, .. } => {
                self.key_probe = Some(std::time::Instant::now());
                if self.focus == Focus::Editor && !key.is_modifier() && crate::agent::follow::is_agent_group(self, self.active_group) {
                    crate::agent::follow::user_interacted(self);
                }
                if self.focus == Focus::Editor && self.overlay_event(ev, cx) {
                    return;
                }
                let ctx = self.context();
                let ks = ferrum_gfx::Keystroke::new(*key, *mods);
                // A binding of a command that does not exist (its feature is off) takes no part,
                // as if its `when` were false: no toast, nothing runs.
                let exists = |c: &str| self.commands.exists(c);
                let resolution = if self.chord.is_empty() && ctx.get("chatTerminalFocus") && crate::agent::termchat::view::program_key(ks) {
                    // the program's own keys in a terminal chat: Ctrl+PageUp
                    // and Ctrl+PageDown switch no panel terminal or editor out of sight
                    Resolution::None
                } else if ctx.get("terminalFocus") && self.mode == crate::agent_mode::WindowMode::Agent {
                    // a terminal chat's terminal in Agent Mode: a chord runs
                    // a command only when the skip-shell list lets it past the program AND Agent
                    // Mode allows it (the chat terminal's own commands count as
                    // allowed); every other chord is the program's
                    let skip = crate::terminal::skip_shell_filter(self);
                    crate::agent_mode::commands::resolve_where(self, &self.chord, ks, &ctx, &|c| exists(c) && skip(c))
                } else if ctx.get("terminalFocus") {
                    // The shell owns every chord except the skip-shell commands.
                    let allow = crate::terminal::skip_shell_filter(self);
                    self.keymap.resolve_filtered(&self.chord, ks, &ctx, &|c| exists(c) && allow(c))
                } else if self.mode == crate::agent_mode::WindowMode::Agent {
                    // Only commands flagged for Agent Mode answer keys.
                    crate::agent_mode::commands::resolve(self, &self.chord, ks, &ctx)
                } else {
                    self.keymap.resolve_filtered(&self.chord, ks, &ctx, &exists)
                };
                match resolution {
                    Resolution::Pending => {
                        if !key.is_modifier() {
                            self.chord.push(ks);
                        }
                        cx.request_redraw();
                    }
                    Resolution::Command(c, args) => {
                        self.chord.clear();
                        if !matches!(c.as_str(), "workbench.action.focusNextPart" | "workbench.action.focusPreviousPart") {
                            self.chrome_focus = None;
                        }
                        self.run_command(cx, &c, &args);
                    }
                    Resolution::ChordFailed => {
                        let mut seq = self.chord.clone();
                        seq.push(ks);
                        self.chord.clear();
                        self.toasts.push(
                            Level::Info,
                            &format!("The key combination ({}) is not a command.", crate::keymap::format_label(&seq)),
                        );
                        cx.request_redraw();
                    }
                    Resolution::None => self.deliver_key(ev, key, text.as_deref(), cx),
                }
                return;
            }
            Event::TextInput(_) | Event::ImePreedit { .. } => {
                if self.focus == Focus::Editor && self.overlay_event(ev, cx) {
                    return;
                }
                self.deliver_text(ev, cx);
                return;
            }
            Event::KeyUp { .. } | Event::ModifiersChanged(_) => return,
            _ => {}
        }
        // 5. Mouse.
        self.handle_mouse(ev, cx);
    }

    fn overlay_event(&mut self, ev: &Event, cx: &mut Cx) -> bool {
        if self.overlays.is_empty() {
            return false;
        }
        // The find widget owns keys while it has focus; an overlay only hears about its own
        // document (the active one).
        let find_focused = self.active_view().is_some_and(|v| v.find.focus != FindFocus::None);
        if find_focused {
            return false;
        }
        let active = self.active_doc_id();
        let mut ovs = std::mem::take(&mut self.overlays);
        let mut handled = false;
        for o in ovs.iter_mut().rev() {
            if Some(o.doc()) != active {
                continue;
            }
            if o.event(self, ev, cx, ferrum_gfx::Rect::ZERO) {
                handled = true;
                break;
            }
        }
        ovs.append(&mut self.overlays);
        self.overlays = ovs;
        self.overlays.retain(|o| !o.is_closed());
        if handled {
            cx.request_redraw();
        }
        handled
    }

    /// A key no binding claimed: give it to the focused part.
    fn deliver_key(&mut self, ev: &Event, key: &Key, text: Option<&str>, cx: &mut Cx) {
        match self.focus {
            Focus::Editor => {
                let find_focus = self.active_view().map(|v| v.find.focus).unwrap_or(FindFocus::None);
                if find_focus != FindFocus::None {
                    self.find_input_event(ev, cx);
                    return;
                }
                // A pane tab (the Settings editor) takes the keys no binding claimed.
                if self.active_pane_event(ev, cx) {
                    return;
                }
                // The welcome page of an empty group.
                if self.groups.get(self.active_group).is_some_and(|g| g.tabs.is_empty()) {
                    let mods = if let Event::KeyDown { mods, .. } = ev { *mods } else { ferrum_gfx::Modifiers::NONE };
                    super::welcome::key(self, cx, *key, mods);
                    return;
                }
                if let Some(t) = text
                    && !t.is_empty()
                {
                    let t = t.to_string();
                    self.type_text(&t);
                    cx.request_redraw();
                } else if *key == Key::Escape {
                    self.overlays.clear();
                    cx.request_redraw();
                }
            }
            Focus::Sidebar if self.mode == crate::agent_mode::WindowMode::Agent => crate::agent_mode::nav::key(self, ev, cx),
            Focus::Pane => crate::agent_mode::pane::key(self, ev, cx),
            Focus::Sidebar => {
                let i = self.sidebar.active;
                let rect = self.layout.sidebar_content;
                super::views::with_sidebar(self, i, |v, wb| v.event(wb, ev, cx, rect));
                cx.request_redraw();
            }
            Focus::Panel => {
                let i = self.panel.active;
                let rect = self.layout.panel_content;
                super::views::with_panel(self, i, |v, wb| v.event(wb, ev, cx, rect));
                cx.request_redraw();
            }
            Focus::Aux if crate::agent_mode::pages::on_page(self) => crate::agent_mode::pages::key(self, ev, cx),
            Focus::Aux => {
                let i = self.aux.active;
                let rect = self.layout.aux_content;
                super::views::with_aux(self, i, |v, wb| v.event(wb, ev, cx, rect));
                cx.request_redraw();
            }
        }
    }

    fn deliver_text(&mut self, ev: &Event, cx: &mut Cx) {
        match self.focus {
            Focus::Editor => {
                let find_focus = self.active_view().map(|v| v.find.focus).unwrap_or(FindFocus::None);
                if self.active_pane_event(ev, cx) {
                } else if find_focus != FindFocus::None {
                    self.find_input_event(ev, cx);
                } else if let Event::TextInput(t) = ev {
                    let t = t.clone();
                    self.type_text(&t);
                }
                cx.request_redraw();
            }
            Focus::Sidebar | Focus::Panel | Focus::Aux | Focus::Pane => self.deliver_key(ev, &Key::Unknown, None, cx),
        }
    }

    /// Insert typed text at every caret.
    pub fn type_text(&mut self, text: &str) {
        let t = text.to_string();
        self.edit_active(|b, s, cfg| ferrum_text::commands::insert_text(b, s, &t, cfg));
    }

    /// Route an event to the focused find / replace input.
    fn find_input_event(&mut self, ev: &Event, cx: &mut Cx) {
        let m = self.m;
        let Some(g) = self.groups.get_mut(self.active_group) else { return };
        let Some(view) = g.active_view_mut() else { return };
        let before = view.find.query().to_string();
        let (r, which) = match view.find.focus {
            FindFocus::Replace => (view.find.replace.event(ev, cx), FindFocus::Replace),
            _ => (view.find.input.event(ev, cx), FindFocus::Find),
        };
        if which == FindFocus::Find && view.find.query() != before
            && let Some(doc) = self.docs.get(view.doc) {
                let caret = view.sels.primary().start();
                view.find.refresh(doc, caret);
                // Incremental: select the first match from where the search started.
                if let Some(i) = view.find.next_index(caret, true) {
                    let mr = view.find.matches[i].clone();
                    view.sels.set_single(ferrum_text::Selection::new(mr.start, mr.end));
                    view.find.current = Some(i);
                    view.reveal(doc, &m, true);
                }
            }
        if r.handled || r.changed {
            cx.request_redraw();
        }
    }

    // ------------------------------------------------------------------ menus

    pub fn open_context_menu(&mut self, pos: Point, entries: Vec<MenuEntry>) {
        let entries = crate::menu::available_entries(entries, &|c| self.commands.exists(c));
        if entries.is_empty() {
            return;
        }
        let keys = entries.iter().map(|e| self.entry_key(e)).collect();
        let mut m = PopupMenu::new(entries, pos, keys);
        m.selected = None;
        self.context_menu = Some(m);
    }

    /// [`Workbench::open_context_menu`] with the items labelled in `disabled` dimmed: they do
    /// nothing when chosen (Copy with nothing selected).
    pub fn open_context_menu_with(&mut self, pos: Point, entries: Vec<MenuEntry>, disabled: &[&str]) {
        self.open_context_menu(pos, entries);
        if let Some(m) = self.context_menu.as_mut() {
            m.disabled = m.entries.iter().enumerate().filter(|(_, e)| matches!(e, MenuEntry::Item { label, .. } if disabled.contains(&label.as_str()))).map(|(i, _)| i).collect();
        }
    }

    fn entry_key(&self, e: &MenuEntry) -> Option<String> {
        match e {
            MenuEntry::Item { command, key, .. } => key.clone().or_else(|| self.keymap.label_for(command)),
            MenuEntry::Separator => None,
        }
    }

    pub fn open_menu(&mut self, i: usize) {
        let menus = crate::menu::menubar();
        let Some(mut def) = menus.into_iter().nth(i) else { return };
        def.entries = crate::menu::available_entries(def.entries, &|c| self.commands.exists(c));
        let origin = match self.hits_rect_of(Hit::MenuTitle(i)) {
            Some(r) => Point::new(r.x, r.bottom() + 2.0),
            None => Point::new(0.0, self.layout.titlebar.bottom()),
        };
        let keys = def.entries.iter().map(|e| self.entry_key(e)).collect();
        self.menu_open = Some((i, PopupMenu::new(def.entries, origin, keys)));
    }

    fn hits_rect_of(&self, h: Hit) -> Option<ferrum_gfx::Rect> {
        // HitMap has no reverse lookup; recompute from the title layout via hit tests.
        let tb = self.layout.titlebar;
        let mut x = tb.x;
        while x < tb.right() {
            let p = Point::new(x, tb.y + tb.h * 0.5);
            if let Some((r, hh)) = self.hits.hit_rect(p)
                && hh == h
            {
                return Some(r);
            }
            x += 4.0;
        }
        None
    }

    /// Returns true when the event was consumed by an open menu.
    fn handle_menus(&mut self, ev: &Event, cx: &mut Cx) -> bool {
        let is_ctx = self.context_menu.is_some();
        if !is_ctx && self.menu_open.is_none() {
            return false;
        }
        let run: Option<(String, Value)>;
        {
            let menu = match (&mut self.context_menu, &mut self.menu_open) {
                (Some(m), _) => m,
                (None, Some((_, m))) => m,
                _ => return false,
            };
            match ev {
                Event::KeyDown { key, .. } => match key {
                    Key::Escape => {
                        self.context_menu = None;
                        self.menu_open = None;
                        return true;
                    }
                    Key::Down => {
                        menu.move_selection(true);
                        return true;
                    }
                    Key::Up => {
                        menu.move_selection(false);
                        return true;
                    }
                    Key::Left | Key::Right if !is_ctx => {
                        let n = self.menu_titles.len();
                        let cur = self.menu_open.as_ref().map(|(i, _)| *i).unwrap_or(0);
                        let next = if *key == Key::Right { (cur + 1) % n } else { (cur + n - 1) % n };
                        self.open_menu(next);
                        if let Some((_, m)) = self.menu_open.as_mut() {
                            m.move_selection(true);
                        }
                        return true;
                    }
                    Key::Enter | Key::Space => {
                        run = match menu.selected_entry() {
                            Some(MenuEntry::Item { command, args, .. }) => Some((command.clone(), args.clone())),
                            _ => None,
                        };
                    }
                    _ => return true,
                },
                Event::MouseMove { pos, .. } => {
                    let h = menu.hit(*pos);
                    let mut changed = false;
                    if h.is_some() && menu.selected != h {
                        menu.selected = h;
                        changed = true;
                    }
                    // Hovering another title switches menus.
                    if !is_ctx
                        && let Some(Hit::MenuTitle(i)) = self.hits.hit(*pos)
                        && self.menu_open.as_ref().is_some_and(|(cur, _)| *cur != i)
                    {
                        self.open_menu(i);
                        changed = true;
                    }
                    if changed {
                        cx.request_redraw();
                    }
                    return true;
                }
                Event::MouseDown { pos, .. } => {
                    if let Some(i) = menu.hit(*pos) {
                        if menu.disabled.contains(&i) {
                            // a dimmed item: the menu stays, nothing runs
                            return true;
                        }
                        run = match &menu.entries[i] {
                            MenuEntry::Item { command, args, .. } => Some((command.clone(), args.clone())),
                            _ => None,
                        };
                    } else if menu.rect.contains(*pos) {
                        return true;
                    } else {
                        // Click outside closes; clicking the open title just closes.
                        let on_title = matches!(self.hits.hit(*pos), Some(Hit::MenuTitle(_)));
                        self.context_menu = None;
                        self.menu_open = None;
                        return on_title;
                    }
                }
                Event::MouseUp { .. } | Event::Scroll { .. } => return true,
                _ => return false,
            }
        }
        self.context_menu = None;
        self.menu_open = None;
        if let Some((c, a)) = run {
            self.run_command(cx, &c, &a);
        }
        true
    }

    // ------------------------------------------------------------------ quick input

    fn handle_quick(&mut self, ev: &Event, cx: &mut Cx) -> bool {
        if !matches!(
            ev,
            Event::KeyDown { .. }
                | Event::TextInput(_)
                | Event::ImePreedit { .. }
                | Event::MouseDown { .. }
                | Event::MouseMove { .. }
                | Event::MouseUp { .. }
                | Event::Scroll { .. }
        ) {
            return false;
        }
        // Workbench-level shortcuts still work while open (e.g. ctrl+shift+p switches mode).
        if let Event::KeyDown { key, mods, .. } = ev
            && (mods.ctrl || matches!(key, Key::F(_)))
            && !matches!(key, Key::Char('a' | 'c' | 'v' | 'x' | 'z' | 'y' | 'n' | 'p') if !mods.shift)
        {
            let ctx = self.context();
            let ks = ferrum_gfx::Keystroke::new(*key, *mods);
            let r = if self.mode == crate::agent_mode::WindowMode::Agent { crate::agent_mode::commands::resolve(self, &[], ks, &ctx) } else { self.keymap.resolve_filtered(&[], ks, &ctx, &|c| self.commands.exists(c)) };
            if let Resolution::Command(c, args) = r {
                self.run_command(cx, &c, &args);
                return true;
            }
        }
        let Some(q) = self.quick.as_mut() else { return false };
        let outcome = q.event(ev, cx);
        match outcome {
            QuickOutcome::Accept => quick_input::accept(self, cx),
            QuickOutcome::Cancel => quick_input::cancel(self, cx),
            QuickOutcome::Changed => quick_input::refresh(self),
            QuickOutcome::SelectionMoved => quick_input::selection_moved(self),
            QuickOutcome::Complete => crate::dialogs::simple::complete(self),
            QuickOutcome::None => {}
        }
        cx.request_redraw();
        // Mouse moves outside still update hover elsewhere? Keep the quick input modal.
        !matches!(ev, Event::MouseMove { .. }) || self.quick.as_ref().is_some_and(|q| q.rect.contains(ev.pos().unwrap_or_default()))
    }

    // ------------------------------------------------------------------ mouse

    fn set_focus(&mut self, f: Focus, cx: &mut Cx) {
        // Agent Mode: the editor and panel are not on screen; the chat keeps the keyboard,
        // the side bar's place is the navigation.
        // The side pane and the sign-in sheet (the panel's place) take it too.
        let f = if self.mode == crate::agent_mode::WindowMode::Agent && !crate::agent_mode::pane::focusable(self, f) { Focus::Aux } else { f };
        if self.focus == f {
            return;
        }
        let old = self.focus;
        self.focus = f;
        if old == Focus::Editor && self.editor.auto_save == "onFocusChange" {
            self.autosave(cx);
        }
        let si = self.sidebar.active;
        super::views::with_sidebar(self, si, |v, wb| v.on_focus(wb, f == Focus::Sidebar));
        let pi = self.panel.active;
        super::views::with_panel(self, pi, |v, wb| v.on_focus(wb, f == Focus::Panel));
        let ai = self.aux.active;
        super::views::with_aux(self, ai, |v, wb| v.on_focus(wb, f == Focus::Aux));
        self.reset_blink(cx);
    }

    /// Focus the Secondary Side Bar (shows it if hidden).
    pub fn focus_aux(&mut self, cx: &mut Cx) {
        self.aux.visible = true;
        if self.focus == Focus::Aux {
            let ai = self.aux.active;
            super::views::with_aux(self, ai, |v, wb| v.on_focus(wb, true));
        }
        self.set_focus(Focus::Aux, cx);
    }

    /// Focus the side bar (shows it if hidden).
    pub fn focus_sidebar(&mut self, cx: &mut Cx) {
        if self.mode == crate::agent_mode::WindowMode::Agent {
            self.am.nav.visible = true;
            self.set_focus(Focus::Sidebar, cx);
            return;
        }
        self.sidebar.visible = true;
        self.set_focus(Focus::Sidebar, cx);
    }

    /// Agent Mode's side pane takes the keyboard (opened by a key).
    pub fn set_focus_pane(&mut self, cx: &mut Cx) {
        self.set_focus(Focus::Pane, cx);
    }

    pub fn focus_panel(&mut self, cx: &mut Cx) {
        self.panel.visible = true;
        self.set_focus(Focus::Panel, cx);
    }

    pub fn focus_editor(&mut self, cx: &mut Cx) {
        self.set_focus(Focus::Editor, cx);
        if let Some(v) = self.active_view_mut() {
            v.find.set_focus(FindFocus::None);
        }
    }

    /// The mouse path (keyboard activation of a chrome item clicks its centre).
    pub(super) fn mouse_event(&mut self, ev: &Event, cx: &mut Cx) {
        self.handle_mouse(ev, cx);
    }

    fn handle_mouse(&mut self, ev: &Event, cx: &mut Cx) {
        if matches!(ev, Event::MouseDown { .. }) {
            // the focus ring is for keyboard focus only
            self.chrome_focus = None;
        }
        if crate::lsp::mouse_event(self, ev, cx) {
            return;
        }
        let m = self.m;
        let l = self.layout.clone();
        match ev {
            Event::MouseMove { pos, .. } => {
                let pos = *pos;
                if self.handle_drag_move(pos, cx) {
                    return;
                }
                let hover = self.hits.hit(pos);
                if hover != self.hover {
                    self.hover = hover;
                    cx.request_redraw();
                }
                let prev_status_hover = self.status.hover;
                self.status.hover = if l.status.contains(pos) { self.status.hit(pos) } else { None };
                if self.status.hover != prev_status_hover
                    && self.status.hover.and_then(|i| self.status.item(i)).is_some_and(|it| it.id == "lsp.status")
                {
                    // The tooltip of the language-server item opens: read the numbers now.
                    crate::lsp::status_hovered(self);
                }
                let mut cursor = match hover {
                    Some(Hit::SidebarSash) | Some(Hit::AuxSash) | Some(Hit::GroupSash(_)) => CursorIcon::ResizeEw,
                    Some(Hit::PanelSash) => CursorIcon::ResizeNs,
                    _ => CursorIcon::Default,
                };
                for (gi, g) in self.groups.iter_mut().enumerate() {
                    let th = g.hit(pos);
                    if th != g.hover {
                        g.hover = th;
                        cx.request_redraw();
                    }
                    let _ = gi;
                    if let Some(v) = g.active_view_mut() {
                        if v.find.visible {
                            let h = v.find.hit(pos);
                            if h != v.find.hover {
                                v.find.hover = h;
                                cx.request_redraw();
                            }
                            if h.is_some() {
                                if matches!(h, Some(FindHit::FindInput | FindHit::ReplaceInput)) {
                                    cursor = CursorIcon::Text;
                                }
                                continue;
                            }
                        }
                        let in_text = v.geo.text.contains(pos) && hover.is_none();
                        if in_text {
                            cursor = CursorIcon::Text;
                        }
                        // `editor.showFoldingControls: mouseover`: chevrons while the pointer
                        // is over the gutter (one frame when it enters / leaves).
                        let r = v.geo.rect;
                        let in_gutter = hover.is_none() && pos.x >= r.x && pos.x < r.x + v.geo.gutter_w && pos.y >= r.y && pos.y < r.bottom();
                        if in_gutter != v.gutter_hover {
                            v.gutter_hover = in_gutter;
                            cx.request_redraw();
                        }
                        // `editor.minimap.showSlider: mouseover`.
                        let in_mm = hover.is_none() && v.geo.minimap.contains(pos);
                        if in_mm != v.minimap.hover {
                            v.minimap.hover = in_mm;
                            cx.request_redraw();
                        }
                        if v.fold_markers.iter().any(|(m, _)| m.contains(pos)) {
                            cursor = CursorIcon::Pointer;
                        }
                        let doc = self.docs.get(v.doc);
                        if let Some(doc) = doc {
                            let vm = v.vmetrics(doc, &m);
                            let was = v.vbar.hovered;
                            let _ = v.vbar.mouse_move(pos, v.geo.vbar, vm, &paint_style(&self.theme));
                            if was != v.vbar.hovered {
                                cx.request_redraw();
                            }
                        }
                    }
                }
                // the chat sets it again when its target is still under the pointer; where it was
                // is told to the view that held it, so it also hears the pointer leave
                self.agent.open_file.link_was = std::mem::take(&mut self.agent.open_file.link_hover);
                if l.sidebar_content.contains(pos) || l.panel_content.contains(pos) || l.aux.contains(pos) || self.agent.open_file.link_was {
                    self.route_to_views(ev, pos, cx);
                } else if self.mode == crate::agent_mode::WindowMode::Agent {
                    // Agent Mode's nav gets the move also where no view takes it (the
                    // title bar, the status bar): a row's hover ends there
                    crate::agent_mode::nav::pointer(self, ev, cx);
                }
                self.pane_pointer_event(ev, Some(pos), cx);
                // The page's rows, links and controls take a click: the hand (the same Pointer a link
                // in the editor shows).
                if super::welcome::hover_is_page(hover) {
                    cursor = CursorIcon::Pointer;
                }
                if self.toasts.hover.is_some() || self.agent.open_file.link_hover {
                    cursor = CursorIcon::Pointer;
                }
                cx.set_cursor(cursor);
            }
            Event::MouseLeave => {
                if !self.mouse_down {
                    // The pointer left and no button is down: no mouse-up is coming.
                    self.clear_drag(cx);
                }
                self.hover = None;
                self.status.hover = None;
                // the pointer left the window: Agent Mode's nav row is not hovered any more
                if self.mode == crate::agent_mode::WindowMode::Agent {
                    crate::agent_mode::nav::pointer(self, ev, cx);
                }
                for g in &mut self.groups {
                    g.hover = None;
                    if let Some(v) = g.active_view_mut() {
                        v.gutter_hover = false;
                        v.minimap.hover = false;
                    }
                }
                cx.request_redraw();
            }
            Event::MouseDown {
                button,
                pos,
                click_count,
                mods,
            } => {
                let pos = *pos;
                // Toasts.
                if self.press_toast(cx, pos) {
                    return;
                }
                match self.hits.hit(pos) {
                    Some(h @ (Hit::SidebarSash | Hit::AuxSash | Hit::PanelSash | Hit::GroupSash(_))) => {
                        let start_size = match h {
                            Hit::SidebarSash if self.mode == crate::agent_mode::WindowMode::Agent => self.layout.sidebar.w,
                            Hit::SidebarSash => self.sidebar.size,
                            Hit::AuxSash => self.layout.aux.w,
                            Hit::PanelSash => self.panel.size,
                            Hit::GroupSash(i) => self.layout.groups.get(i.saturating_sub(1)).map(|r| r.w).unwrap_or(0.0),
                            _ => 0.0,
                        };
                        self.drag = Some(WbDrag::Sash { hit: h, start: pos, start_size });
                        return;
                    }
                    Some(Hit::MenuTitle(i)) => {
                        self.open_menu(i);
                        cx.request_redraw();
                        return;
                    }
                    Some(Hit::CommandCenter) => {
                        // What VS Code's command centre does: Quick Open.
                        self.tooltip_hide(cx, true);
                        self.run_command(cx, "workbench.action.quickOpen", &Value::Null);
                        cx.request_redraw();
                        return;
                    }
                    Some(Hit::TitleNav(i)) => {
                        // Disabled (nothing in that direction): the click does nothing.
                        self.tooltip_hide(cx, true);
                        if crate::lsp::nav::can_navigate(self, i == 0) {
                            let cmd = if i == 0 { "workbench.action.navigateBack" } else { "workbench.action.navigateForward" };
                            self.run_command(cx, cmd, &Value::Null);
                        }
                        cx.request_redraw();
                        return;
                    }
                    Some(Hit::TitleShare) => {
                        self.tooltip_hide(cx, true);
                        crate::collab::ui::share_clicked(self, cx);
                        return;
                    }
                    Some(Hit::TitleAvatars) => {
                        self.tooltip_hide(cx, true);
                        self.run_command(cx, "ferrum.collab.showParticipants", &Value::Null);
                        return;
                    }
                    Some(Hit::TitleOpenInEditor) => {
                        self.tooltip_hide(cx, true);
                        self.run_command(cx, crate::agent_mode::OPEN_IN_EDITOR, &Value::Null);
                        cx.request_redraw();
                        return;
                    }
                    Some(Hit::TitleNavToggle) => {
                        self.tooltip_hide(cx, true);
                        self.run_command(cx, "workbench.action.toggleSidebarVisibility", &Value::Null);
                        cx.request_redraw();
                        return;
                    }
                    Some(Hit::TitleNewChat) => {
                        self.tooltip_hide(cx, true);
                        crate::agent_mode::nav::title_new_chat(self, cx);
                        cx.request_redraw();
                        return;
                    }
                    Some(Hit::TitleAgentMode) if *button == MouseButton::Left => {
                        self.tooltip_hide(cx, true);
                        self.run_command(cx, crate::agent_mode::SWITCH_TO_AGENT, &Value::Null);
                        cx.request_redraw();
                        return;
                    }
                    // a right or middle click on it does nothing
                    Some(Hit::TitleAgentMode) => return,
                    Some(Hit::TitleChat) if *button == MouseButton::Right => {
                        self.tooltip_hide(cx, true);
                        self.open_context_menu(pos, vec![MenuEntry::item("Switch to Agent Mode", crate::agent_mode::SWITCH_TO_AGENT)]);
                        cx.request_redraw();
                        return;
                    }
                    Some(Hit::TitleChat) => {
                        self.tooltip_hide(cx, true);
                        self.run_command(cx, "workbench.action.chat.toggle", &Value::Null);
                        cx.request_redraw();
                        return;
                    }
                    Some(Hit::TitleLayout(i)) => {
                        self.tooltip_hide(cx, true);
                        let cmd = match i {
                            0 => "workbench.action.toggleSidebarVisibility",
                            1 => "workbench.action.togglePanel",
                            _ => "workbench.action.toggleAuxiliaryBar",
                        };
                        self.run_command(cx, cmd, &Value::Null);
                        cx.request_redraw();
                        return;
                    }
                    Some(Hit::Activity(i)) => {
                        self.activity_clicked(i, cx);
                        return;
                    }
                    Some(Hit::ActivityManage) => {
                        let entries = vec![
                            MenuEntry::item("Command Palette...", "workbench.action.showCommands"),
                            MenuEntry::Separator,
                            MenuEntry::item("Settings (JSON)", "workbench.action.openSettingsJson"),
                            MenuEntry::item("Keyboard Shortcuts (JSON)", "workbench.action.openGlobalKeybindingsFile"),
                            MenuEntry::item("Color Theme", "workbench.action.selectTheme"),
                        ];
                        let p = Point::new(l.activity.right(), pos.y - m.px(150.0));
                        self.open_context_menu(p, entries);
                        cx.request_redraw();
                        return;
                    }
                    Some(Hit::PanelTab(i)) => {
                        self.panel.active = i;
                        self.set_focus(Focus::Panel, cx);
                        cx.request_redraw();
                        return;
                    }
                    Some(Hit::PanelClose) => {
                        self.panel.visible = false;
                        self.set_focus(Focus::Editor, cx);
                        cx.request_redraw();
                        return;
                    }
                    Some(Hit::PanelMaximize) => {
                        self.panel_maximized = !self.panel_maximized;
                        cx.request_redraw();
                        return;
                    }
                    Some(Hit::Status(_)) | Some(Hit::ToastClose(_)) | Some(Hit::SidebarAction(_)) => {}
                    Some(Hit::WelcomeAction(i)) => {
                        if let Some((_, cmd)) = super::welcome::COMPACT.get(i) {
                            self.run_command(cx, cmd, &Value::Null);
                        }
                        return;
                    }
                    Some(Hit::Welcome(n)) => {
                        self.set_focus(Focus::Editor, cx);
                        if let Some(gi) = self.groups.iter().position(|g| g.rect.contains(pos)) {
                            self.active_group = gi;
                        }
                        super::welcome::clicked(self, cx, n);
                        return;
                    }
                    None => {}
                }
                if l.status.contains(pos) {
                    if let Some(i) = self.status.hit(pos)
                        && let Some(it) = self.status.item(i)
                        && let Some(c) = it.command.clone()
                    {
                        let args = it.args.clone();
                        self.run_command(cx, &c, &args);
                    }
                    return;
                }
                if l.sidebar.contains(pos) {
                    self.set_focus(Focus::Sidebar, cx);
                    self.route_to_views(ev, pos, cx);
                    cx.request_redraw();
                    return;
                }
                if l.panel.contains(pos) {
                    self.set_focus(Focus::Panel, cx);
                    self.route_to_views(ev, pos, cx);
                    cx.request_redraw();
                    return;
                }
                if l.aux.contains(pos) {
                    self.set_focus(Focus::Aux, cx);
                    self.route_to_views(ev, pos, cx);
                    cx.request_redraw();
                    return;
                }
                if l.pane.contains(pos) {
                    self.set_focus(Focus::Pane, cx);
                    self.route_to_views(ev, pos, cx);
                    cx.request_redraw();
                    return;
                }
                if *button == MouseButton::Left && super::breadcrumbs::press(self, pos, cx) {
                    return;
                }
                for gi in 0..self.groups.len() {
                    // A followed group: the follow bar, else a click there stops
                    // following.
                    if self.groups[gi].rect.contains(pos) && crate::collab::follow::group_press(self, gi, pos, cx) {
                        return;
                    }
                    // The agent's group: its "Following paused — Resume" bar, else any press
                    // there pauses following.
                    if self.groups[gi].rect.contains(pos) && crate::agent::follow::group_press(self, gi, pos, cx) {
                        cx.request_redraw();
                        return;
                    }
                    if !self.groups[gi].rect.contains(pos) {
                        continue;
                    }
                    if self.active_group != gi {
                        self.active_group = gi;
                    }
                    self.set_focus(Focus::Editor, cx);
                    if let Some(th) = self.groups[gi].hit(pos) {
                        self.tab_clicked(gi, th, *button, pos, *click_count, cx);
                    } else if self.groups[gi].active_tab().is_some_and(|t| t.pane_kind().is_some()) {
                        let (ti, r) = (self.groups[gi].active, self.groups[gi].rect);
                        super::pane::with_pane(self, gi, ti, |p, wb| p.event(wb, ev, cx, r));
                    } else {
                        self.editor_mouse_down(gi, *button, pos, *click_count, *mods, cx);
                    }
                    cx.request_redraw();
                    return;
                }
            }
            Event::MouseUp { pos, .. } => {
                let drag = self.drag.take();
                if matches!(drag, Some(WbDrag::Sash { hit: Hit::SidebarSash, .. })) && self.mode == crate::agent_mode::WindowMode::Agent {
                    crate::agent_mode::nav::save_state(self);
                }
                if let Some(WbDrag::Tab { group, index, moved, .. }) = drag
                    && moved
                {
                    let g = &mut self.groups[group];
                    let to = g.drop_index(pos.x);
                    if to != index && index < g.tabs.len() {
                        let t = g.tabs.remove(index);
                        g.tabs.insert(to.min(g.tabs.len()), t);
                        g.activate(to.min(g.tabs.len() - 1));
                    }
                }
                for g in &mut self.groups {
                    if let Some(v) = g.active_view_mut() {
                        v.drag = None;
                        v.minimap.drag = None;
                        v.vbar.mouse_up();
                        v.hbar.mouse_up();
                    }
                }
                self.timers.cancel(cx, TIMER_AUTOSCROLL);
                self.pane_pointer_event(ev, None, cx);
                self.route_to_views(ev, *pos, cx);
                cx.request_redraw();
            }
            Event::Scroll { delta, pos, mods, precise } => {
                let pos = *pos;
                if mods.ctrl {
                    let cmd = if delta.y < 0.0 { "workbench.action.zoomIn" } else { "workbench.action.zoomOut" };
                    self.run_command(cx, cmd, &Value::Null);
                    return;
                }
                // An expanded toast scrolls its own lines.
                if !self.toasts.list.is_empty() {
                    let hit = self.toasts.layout(self.toast_area(), &self.m).into_iter().find(|b| b.rect.contains(pos)).map(|b| b.id);
                    if let Some(id) = hit {
                        let lines = (delta.y / 20.0).round() as i64;
                        if self.toasts.scroll_toast(id, if lines == 0 { delta.y.signum() as i64 } else { lines }) {
                            cx.request_redraw();
                        }
                        return;
                    }
                }
                if l.sidebar.contains(pos) || l.panel.contains(pos) || l.aux.contains(pos) || l.pane.contains(pos) {
                    self.route_to_views(ev, pos, cx);
                    return;
                }
                if let Some(gi) = self.groups.iter().position(|g| g.rect.contains(pos)) {
                    crate::collab::follow::user_scrolled(self, gi, cx);
                    if crate::agent::follow::is_agent_group(self, gi) {
                        crate::agent::follow::user_interacted(self);
                    }
                }
                if self.pane_pointer_event(ev, Some(pos), cx) {
                    return;
                }
                if let Some(gi) = self.groups.iter().position(|g| g.rect.contains(pos) && g.tabs.is_empty())
                    && self.welcome.painted == Some(true)
                    && self.welcome.group == gi
                {
                    super::welcome::scroll(self, cx, delta.y);
                    return;
                }
                for g in &mut self.groups {
                    if g.strip.contains(pos) {
                        g.scroll_tabs(delta.y + delta.x);
                        cx.request_redraw();
                        return;
                    }
                    if !g.body.contains(pos) {
                        continue;
                    }
                    let Some(v) = g.active_view_mut() else { return };
                    let Some(doc) = self.docs.get(v.doc) else { return };
                    let (dy, dx) = if mods.shift { (0.0, delta.y) } else { (delta.y, delta.x) };
                    let precise = *precise || !self.editor.smooth_scrolling;
                    v.wheel(doc, &m, dy, dx, precise);
                    if let Some(Drag::Select { .. }) = v.drag
                        && let Some(p) = v.drag_pos
                    {
                        v.drag_to(doc, p, &m);
                    }
                    cx.request_redraw();
                    return;
                }
            }
            _ => {}
        }
    }

    /// Give a key / text event to the active tab of the active group when it is a pane.
    fn active_pane_event(&mut self, ev: &Event, cx: &mut Cx) -> bool {
        let gi = self.active_group;
        let Some(g) = self.groups.get(gi) else { return false };
        if !g.active_tab().is_some_and(|t| t.pane_kind().is_some()) {
            return false;
        }
        let (ti, r) = (g.active, g.rect);
        super::pane::with_pane(self, gi, ti, |p, wb| p.event(wb, ev, cx, r)).unwrap_or(false)
    }

    /// Pointer events (move, up, wheel) for the panes on screen: the one under `pos`
    /// (`None`: every one, for a mouse-up). True when one used it.
    fn pane_pointer_event(&mut self, ev: &Event, pos: Option<Point>, cx: &mut Cx) -> bool {
        let mut used = false;
        for gi in 0..self.groups.len() {
            let g = &self.groups[gi];
            if !g.active_tab().is_some_and(|t| t.pane_kind().is_some()) {
                continue;
            }
            if let Some(p) = pos
                && !g.rect.contains(p)
                && !matches!(ev, Event::MouseMove { .. })
            {
                continue;
            }
            let (ti, r) = (g.active, g.rect);
            used |= super::pane::with_pane(self, gi, ti, |p, wb| p.event(wb, ev, cx, r)).unwrap_or(false);
        }
        used
    }

    fn route_to_views(&mut self, ev: &Event, pos: Point, cx: &mut Cx) {
        let l = self.layout.clone();
        if self.mode == crate::agent_mode::WindowMode::Agent {
            // the navigation takes the side bar's place
            if l.sidebar.contains(pos) || matches!(ev, Event::MouseUp { .. } | Event::MouseMove { .. }) {
                crate::agent_mode::nav::pointer(self, ev, cx);
            }
            // the sign-in sheet's close cross
            if matches!(ev, Event::MouseDown { .. }) && crate::agent_mode::pane::sheet_pointer(self, pos, cx) {
                return;
            }
            // the side pane
            if l.pane.contains(pos) || (matches!(ev, Event::MouseUp { .. } | Event::MouseMove { .. }) && l.pane.w > 0.0) {
                crate::agent_mode::pane::pointer(self, ev, cx);
            }
        } else if l.sidebar_content.contains(pos) || ((matches!(ev, Event::MouseUp { .. }) || (matches!(ev, Event::MouseMove { .. }) && self.agent.open_file.link_was)) && l.sidebar.w > 0.0) {
            let i = self.sidebar.active;
            super::views::with_sidebar(self, i, |v, wb| v.event(wb, ev, cx, l.sidebar_content));
        }
        if l.panel_content.contains(pos) || ((matches!(ev, Event::MouseUp { .. }) || (matches!(ev, Event::MouseMove { .. }) && self.agent.open_file.link_was)) && l.panel.h > 0.0) {
            let i = self.panel.active;
            super::views::with_panel(self, i, |v, wb| v.event(wb, ev, cx, l.panel_content));
        }
        if (l.aux.contains(pos) || (matches!(ev, Event::MouseUp { .. } | Event::MouseMove { .. }) && l.aux.w > 0.0)) && !crate::agent_mode::pages::pointer(self, ev, cx) {
            let i = self.aux.active;
            super::views::with_aux(self, i, |v, wb| v.event(wb, ev, cx, l.aux_content));
        }
    }

    fn activity_clicked(&mut self, slot: usize, cx: &mut Cx) {
        let i = match self.activity_slot_view(slot) {
            Ok(i) => i,
            Err(k) => {
                let cmd = if k == 0 { "workbench.view.search" } else { "workbench.view.scm" };
                self.run_command(cx, cmd, &Value::Null);
                return;
            }
        };
        if self.sidebar.visible && self.sidebar.active == i {
            self.sidebar.visible = false;
            self.set_focus(Focus::Editor, cx);
        } else {
            self.sidebar.active = i;
            self.sidebar.visible = true;
            self.set_focus(Focus::Sidebar, cx);
        }
        cx.request_redraw();
    }

    fn tab_clicked(&mut self, gi: usize, th: TabHit, button: MouseButton, pos: Point, clicks: u32, cx: &mut Cx) {
        match (th, button) {
            (TabHit::Tab(i), MouseButton::Middle) | (TabHit::Close(i), MouseButton::Left) => {
                if let Some(v) = self.groups[gi].tabs.get(i).map(|t| t.id()) {
                    self.close_view(cx, v, false);
                }
            }
            (TabHit::Tab(i), MouseButton::Left) => {
                self.groups[gi].activate(i);
                self.drag = Some(WbDrag::Tab { group: gi, index: i, start_x: pos.x, moved: false });
                if let Some(p) = self.active_doc_view().and_then(|(d, _)| d.path().map(|p| p.to_path_buf())) {
                    self.reveal_in_explorer(&p);
                }
                self.reset_blink(cx);
            }
            (TabHit::Tab(i), MouseButton::Right) => {
                self.groups[gi].activate(i);
                let entries = vec![
                    MenuEntry::item("Close", "workbench.action.closeActiveEditor"),
                    MenuEntry::item("Close Others", "workbench.action.closeOtherEditors"),
                    MenuEntry::item("Close All", "workbench.action.closeAllEditors"),
                    MenuEntry::Separator,
                    MenuEntry::item("Keep Open", "workbench.action.keepEditor"),
                    MenuEntry::item("Copy Path", "copyFilePath"),
                    MenuEntry::item("Reveal in Explorer View", "workbench.files.action.showActiveFileInExplorer"),
                    MenuEntry::Separator,
                    MenuEntry::item("Split Right", "workbench.action.splitEditor"),
                ];
                self.open_context_menu(pos, entries);
            }
            (TabHit::Split, MouseButton::Left) => self.split_editor(cx),
            (TabHit::Strip, MouseButton::Left) if self.groups[gi].tabs.is_empty() => {}
            _ => {}
        }
        if let TabHit::Tab(i) = th
            && button == MouseButton::Left
            && clicks >= 2
            && let Some(t) = self.groups[gi].tabs.get_mut(i)
        {
            t.preview = false;
        }
    }

    fn editor_mouse_down(&mut self, gi: usize, button: MouseButton, pos: Point, clicks: u32, mods: ferrum_gfx::Modifiers, cx: &mut Cx) {
        let m = self.m;
        let theme_style = paint_style(&self.theme);
        // Folding chevrons in the gutter, the `⋯` of a folded line.
        let on_find = self.groups[gi].active_view().is_some_and(|v| v.find.hit(pos).is_some());
        if button == MouseButton::Left && !on_find && !mods.shift && self.fold_click(gi, pos) {
            cx.request_redraw();
            return;
        }
        let Some(view) = self.groups[gi].active_view_mut() else { return };
        // Find widget.
        if let Some(h) = view.find.hit(pos) {
            match h {
                FindHit::FindInput => {
                    view.find.set_focus(FindFocus::Find);
                    let _ = view.find.input.event(&Event::MouseDown { button, pos, click_count: clicks, mods }, cx);
                }
                FindHit::ReplaceInput => {
                    view.find.set_focus(FindFocus::Replace);
                    let _ = view.find.replace.event(&Event::MouseDown { button, pos, click_count: clicks, mods }, cx);
                }
                FindHit::Body => {}
                other => {
                    let cmd = match other {
                        FindHit::ToggleReplace => "editor.action.toggleFindReplace",
                        FindHit::Case => "toggleFindCaseSensitive",
                        FindHit::Word => "toggleFindWholeWord",
                        FindHit::Regex => "toggleFindRegex",
                        FindHit::Prev => "editor.action.previousMatchFindAction",
                        FindHit::Next => "editor.action.nextMatchFindAction",
                        FindHit::Close => "closeFindWidget",
                        FindHit::ReplaceOne => "editor.action.replaceOne",
                        FindHit::ReplaceAll => "editor.action.replaceAll",
                        _ => "",
                    };
                    self.run_command(cx, cmd, &Value::Null);
                }
            }
            return;
        }
        let Some(doc) = self.docs.get(view.doc) else { return };
        if !doc.is_ready() {
            return;
        }
        view.find.set_focus(FindFocus::None);
        let vm = view.vmetrics(doc, &m);
        if let Some(off) = view.vbar.mouse_down(pos, view.geo.vbar, vm, &theme_style) {
            view.scroll.jump(off);
            view.drag = Some(Drag::VBar);
            self.drag = Some(WbDrag::Editor { group: gi });
            return;
        }
        if button == MouseButton::Left && view.minimap_down(doc, pos, &m, &self.editor) {
            self.drag = Some(WbDrag::Editor { group: gi });
            return;
        }
        if view.geo.hbar.h > 0.0
            && let Some(off) = view.hbar.mouse_down(pos, view.geo.hbar, view.hmetrics(), &theme_style)
        {
            view.scroll_x = off;
            view.drag = Some(Drag::HBar);
            self.drag = Some(WbDrag::Editor { group: gi });
            return;
        }
        let in_gutter = pos.x < view.geo.text.x && pos.x >= view.geo.rect.x;
        match button {
            MouseButton::Left => {
                view.mouse_down(doc, pos, clicks, mods, &m, in_gutter);
                view.drag_pos = Some(pos);
                self.drag = Some(WbDrag::Editor { group: gi });
            }
            MouseButton::Middle => {
                // Column selection with the middle button.
                view.mouse_down(doc, pos, 0, ferrum_gfx::Modifiers { alt: true, shift: true, ..Default::default() }, &m, false);
                self.drag = Some(WbDrag::Editor { group: gi });
            }
            MouseButton::Right => {
                let off = view.offset_at(doc, pos, &m);
                if !view.sels.iter().any(|s| s.range().contains(&off)) {
                    view.sels.set_single(ferrum_text::Selection::cursor(off));
                }
                let entries = vec![
                    MenuEntry::item("Cut", "editor.action.clipboardCutAction"),
                    MenuEntry::item("Copy", "editor.action.clipboardCopyAction"),
                    MenuEntry::item("Paste", "editor.action.clipboardPasteAction"),
                    MenuEntry::Separator,
                    MenuEntry::item("Change All Occurrences", "editor.action.changeAll"),
                    MenuEntry::item("Toggle Line Comment", "editor.action.commentLine"),
                    MenuEntry::Separator,
                    MenuEntry::item("Command Palette...", "workbench.action.showCommands"),
                ];
                self.open_context_menu(pos, entries);
            }
            _ => {}
        }
    }

    fn handle_drag_move(&mut self, pos: Point, cx: &mut Cx) -> bool {
        let m = self.m;
        match self.drag {
            Some(WbDrag::Sash { hit, start, start_size }) => {
                match hit {
                    Hit::SidebarSash if self.mode == crate::agent_mode::WindowMode::Agent => {
                        let px = (start_size + pos.x - start.x).max(0.0);
                        let nav = crate::agent_mode::nav::WIDTH_MIN..=crate::agent_mode::nav::WIDTH_MAX;
                        self.am.nav.width = (px / m.px(1.0)).round().clamp(*nav.start(), *nav.end());
                    }
                    Hit::SidebarSash => {
                        self.sidebar.size = (start_size + pos.x - start.x).clamp(super::paint::SIDEBAR_MIN, (self.size.w - 300.0).max(super::paint::SIDEBAR_MIN))
                    }
                    Hit::AuxSash => {
                        self.aux.size = (start_size - (pos.x - start.x)).clamp(super::paint::AUX_MIN, (self.size.w - 300.0).max(super::paint::AUX_MIN))
                    }
                    Hit::PanelSash => self.panel.size = (start_size - (pos.y - start.y)).clamp(80.0, self.size.h - 150.0),
                    Hit::GroupSash(i) => {
                        let total: f32 = self.layout.editor_area.w;
                        let left = (start_size + pos.x - start.x).clamp(150.0, total - 150.0);
                        if self.group_weights.len() >= 2 && i >= 1 {
                            let pair = self.layout.groups.get(i - 1).map(|r| r.w).unwrap_or(0.0)
                                + self.layout.groups.get(i).map(|r| r.w).unwrap_or(0.0);
                            let wsum = self.group_weights[i - 1] + self.group_weights[i];
                            let lw = (left / pair.max(1.0)).clamp(0.1, 0.9);
                            self.group_weights[i - 1] = wsum * lw;
                            self.group_weights[i] = wsum * (1.0 - lw);
                        }
                    }
                    _ => {}
                }
                cx.set_cursor(if hit == Hit::PanelSash { CursorIcon::ResizeNs } else { CursorIcon::ResizeEw });
                cx.request_redraw();
                true
            }
            Some(WbDrag::Tab { group, index, start_x, .. }) => {
                if (pos.x - start_x).abs() > 6.0 {
                    self.drag = Some(WbDrag::Tab { group, index, start_x, moved: true });
                    cx.set_cursor(CursorIcon::Grabbing);
                }
                true
            }
            Some(WbDrag::Editor { group }) => {
                let style = paint_style(&self.theme);
                let Some(view) = self.groups.get_mut(group).and_then(|g| g.active_view_mut()) else { return true };
                let Some(doc) = self.docs.get(view.doc) else { return true };
                match view.drag {
                    Some(Drag::VBar) => {
                        let vm = view.vmetrics(doc, &m);
                        if let Some(off) = view.vbar.mouse_move(pos, view.geo.vbar, vm, &style) {
                            view.scroll.jump(off);
                        }
                    }
                    Some(Drag::HBar) => {
                        if let Some(off) = view.hbar.mouse_move(pos, view.geo.hbar, view.hmetrics(), &style) {
                            view.scroll_x = off;
                        }
                    }
                    Some(Drag::Minimap) => view.minimap_drag(doc, pos, &m),
                    Some(_) => {
                        view.drag_pos = Some(pos);
                        view.drag_to(doc, pos, &m);
                        let t = view.geo.text;
                        if pos.y < t.y || pos.y > t.bottom() || pos.x > t.right() || pos.x < t.x - view.geo.gutter_w {
                            self.timers.request(cx, Duration::from_millis(30), TIMER_AUTOSCROLL);
                        }
                    }
                    None => {}
                }
                cx.set_cursor(CursorIcon::Text);
                cx.request_redraw();
                true
            }
            None => false,
        }
    }

    /// Drag-select autoscroll when the pointer is outside the text area.
    pub(super) fn autoscroll_tick(&mut self, cx: &mut Cx) {
        let m = self.m;
        let Some(WbDrag::Editor { group }) = self.drag else { return };
        let Some(view) = self.groups.get_mut(group).and_then(|g| g.active_view_mut()) else { return };
        let Some(doc) = self.docs.get(view.doc) else { return };
        let Some(pos) = view.drag_pos else { return };
        let t = view.geo.text;
        let dy = if pos.y < t.y {
            -(t.y - pos.y).min(200.0) * 0.5 - 2.0
        } else if pos.y > t.bottom() {
            (pos.y - t.bottom()).min(200.0) * 0.5 + 2.0
        } else {
            0.0
        };
        let dx = if pos.x > t.right() { (pos.x - t.right()).min(100.0) * 0.5 } else { 0.0 };
        if dy == 0.0 && dx == 0.0 {
            return;
        }
        let before = (view.scroll.value(), view.scroll_x);
        let max = view.max_scroll_y(doc, &m);
        let v = (view.scroll.value() + dy).clamp(0.0, max);
        view.scroll.jump(v);
        // Bounded by the widest line (+ a margin): at the end the timer stops re-arming.
        let hmax = view.hmetrics().max_offset();
        view.scroll_x = (view.scroll_x + dx).clamp(0.0, hmax.max(before.1));
        view.drag_to(doc, pos, &m);
        // Nothing moved (top / bottom reached): stop; the next pointer move re-arms it.
        let after = (view.scroll.value(), view.scroll_x);
        if after != before {
            self.timers.request(cx, Duration::from_millis(30), TIMER_AUTOSCROLL);
        }
        cx.request_redraw();
    }
}

//! Terminal commands, default keybindings and scripted-mode helpers.

use super::surface::Surface;
use super::{ID, TerminalView};
use crate::commands::{Command, CommandRegistry};
use crate::keymap::Keymap;
use crate::workbench::{Focus, Workbench};
use ferrum_gfx::Cx;
use ferrum_term::SearchDirection;
use serde_json::Value;
use std::time::Duration;

/// Run `f` on the terminal view (taken out of the workbench while it runs).
pub fn with_view<R>(wb: &mut Workbench, f: impl FnOnce(&mut TerminalView, &mut Workbench) -> R) -> Option<R> {
    let i = wb.panel.index_of(ID)?;
    let mut v = wb.panel.take(i)?;
    let r = v.as_any_mut().downcast_mut::<TerminalView>().map(|t| f(t, wb));
    wb.panel.put(i, v);
    r
}

/// Show the terminal panel and focus it (a deliberate user action: may start a shell).
pub(super) fn show(wb: &mut Workbench, cx: &mut Cx) {
    if let Some(i) = wb.panel.index_of(ID) {
        wb.panel.active = i;
        wb.focus_panel(cx);
        with_view(wb, |v, _| v.user_opened());
    }
}

fn cmd(id: &str, title: &str, f: impl Fn(&mut Workbench, &mut Cx, &Value) + 'static) -> Command {
    Command::new(id, title, f).category("Terminal")
}

pub fn register_commands(r: &mut CommandRegistry) {
    r.register(
        Command::new("workbench.action.terminal.toggleTerminal", "Toggle Terminal", |wb, cx, _| {
            let Some(i) = wb.panel.index_of(ID) else { return };
            if wb.panel.visible && wb.panel.active == i && wb.focus == Focus::Panel {
                wb.panel.visible = false;
                wb.focus_editor(cx);
            } else {
                wb.panel.active = i;
                wb.focus_panel(cx);
                with_view(wb, |v, _| v.user_opened());
            }
        })
        .category("View"),
    );
    // "Don't show again" of the missing-symbol hint.
    r.register(
        Command::new("ferrum.terminal.dontShowSymbolHint", "Don't Show the Missing Symbol Hint Again", |wb, _cx, _| {
            wb.toasts.dismiss_key(super::SYMBOL_HINT_TOAST);
            if !wb.store.state.dont_show.iter().any(|k| k == super::DONT_SHOW_SYMBOL_HINT) {
                wb.store.state.dont_show.push(super::DONT_SHOW_SYMBOL_HINT.into());
                wb.store.save_in_background();
            }
        })
        .hidden(),
    );
    r.register(cmd("workbench.action.terminal.new", "Create New Terminal", |wb, cx, _| {
        show(wb, cx);
        with_view(wb, |v, _| v.request_new());
    }));
    // VS Code's "Create New Integrated Terminal (Local)": a shell on this machine in a
    // remote window (the same as Create New Terminal in a local one).
    r.register(cmd("workbench.action.terminal.newLocal", "Create New Integrated Terminal (Local)", |wb, cx, _| {
        show(wb, cx);
        with_view(wb, |v, _| v.request_new_local());
    }));
    r.register(cmd("workbench.action.terminal.focus", "Focus Terminal", |wb, cx, _| {
        show(wb, cx);
    }));
    r.register(cmd("workbench.action.terminal.kill", "Kill the Active Terminal Instance", |wb, cx, _| {
        with_view(wb, |v, wb| {
            let i = v.active;
            v.close_tab(i, wb, cx);
        });
    }));
    r.register(cmd("workbench.action.terminal.clear", "Clear", |wb, _, _| {
        with_view(wb, |v, _| {
            if let Some(t) = v.active_tab()
                && t.exited.is_none()
            {
                t.surface.scroll_to_bottom();
                t.surface.term.write(b"\x0c");
            }
        });
    }));
    r.register(cmd("workbench.action.terminal.focusNext", "Focus Next Terminal", |wb, cx, _| {
        with_view(wb, |v, _| {
            let n = v.tab_count();
            if n > 1 {
                let to = (v.active + 1) % n;
                v.switch_to(to, cx);
            }
        });
    }));
    r.register(cmd("workbench.action.terminal.focusPrevious", "Focus Previous Terminal", |wb, cx, _| {
        with_view(wb, |v, _| {
            let n = v.tab_count();
            if n > 1 {
                let to = (v.active + n - 1) % n;
                v.switch_to(to, cx);
            }
        });
    }));
    r.register(cmd("workbench.action.terminal.runSelectedText", "Run Selected Text In Active Terminal", |wb, cx, _| {
        let from_editor = wb.active_doc_view().map(|(d, v)| {
            let b = &d.buffer;
            let s = v.sels.primary();
            if s.is_empty() {
                let row = b.offset_to_point(s.head).row;
                b.slice(b.line_start(row)..b.line_end(row)).into_owned()
            } else {
                b.slice(s.range()).into_owned()
            }
        });
        // A remote terminal's selection arrives later and is run then.
        let from_term = with_view(wb, |v, _| v.ask_selection(super::Ask::RunSelected)).flatten();
        let Some(text) = from_editor.filter(|t| !t.is_empty()).or(from_term).filter(|t| !t.is_empty()) else { return };
        show(wb, cx);
        with_view(wb, |v, _| v.run_text(text));
    }));
    let scroll = |r: &mut CommandRegistry, id: &str, title: &str, f: fn(&mut Surface)| {
        r.register(cmd(id, title, move |wb, cx, _| {
            // the focused terminal is a terminal chat's: it takes the command
            if crate::agent::termchat::view::act(wb, |_, s| f(s)) {
                cx.request_redraw();
                return;
            }
            with_view(wb, |v, _| {
                if let Some(t) = v.active_tab() {
                    f(&mut t.surface);
                }
            });
            cx.request_redraw();
        }));
    };
    scroll(r, "workbench.action.terminal.scrollToTop", "Scroll to Top", |t| t.scroll_to_top());
    scroll(r, "workbench.action.terminal.scrollToBottom", "Scroll to Bottom", |t| t.scroll_to_bottom());
    scroll(r, "workbench.action.terminal.scrollUp", "Scroll Up", |t| t.scroll(1));
    scroll(r, "workbench.action.terminal.scrollDown", "Scroll Down", |t| t.scroll(-1));
    scroll(r, "workbench.action.terminal.scrollUpPage", "Scroll Up (Page)", |t| t.scroll(t.buf.rows.saturating_sub(1).max(1) as i32));
    scroll(r, "workbench.action.terminal.scrollDownPage", "Scroll Down (Page)", |t| t.scroll(-(t.buf.rows.saturating_sub(1).max(1) as i32)));
    r.register(cmd("workbench.action.terminal.copySelection", "Copy Selection", |wb, cx, _| {
        // a terminal chat's selection when it has the focus
        if crate::agent::termchat::view::act(wb, |wb, s| {
            s.copy(wb, cx);
        }) {
            return;
        }
        with_view(wb, |v, wb| v.copy_selection(wb, cx));
    }));
    r.register(cmd("workbench.action.terminal.paste", "Paste into Active Terminal", |wb, cx, _| {
        // the focused terminal chat's program gets the paste (stripped)
        if crate::agent::termchat::view::act(wb, |wb, s| {
            s.paste(wb, cx);
        }) {
            return;
        }
        with_view(wb, |v, wb| v.paste_clipboard(wb, cx));
    }));
    r.register(cmd("workbench.action.terminal.selectAll", "Select All", |wb, _, _| {
        // the focused terminal chat's screen
        if crate::agent::termchat::view::act(wb, |_, s| s.select_all()) {
            return;
        }
        with_view(wb, |v, _| {
            if let Some(t) = v.active_tab() {
                t.surface.select_all();
            }
        });
    }));
    r.register(cmd("workbench.action.terminal.focusFind", "Focus Find", |wb, cx, _| {
        show(wb, cx);
        with_view(wb, |v, _| v.open_find());
    }));
    r.register(cmd("workbench.action.terminal.hideFind", "Hide Find", |wb, _, _| {
        with_view(wb, |v, _| v.close_find());
    }));
    r.register(cmd("workbench.action.terminal.findNext", "Find Next", |wb, _, _| {
        with_view(wb, |v, _| v.run_search(SearchDirection::Forward));
    }));
    r.register(cmd("workbench.action.terminal.findPrevious", "Find Previous", |wb, _, _| {
        with_view(wb, |v, _| v.run_search(SearchDirection::Backward));
    }));
}

/// Terminal keybindings. Added after the defaults so they win. Keys the shell needs but
/// the workbench binds globally (ctrl+w, ctrl+r, ...) are forwarded while the terminal
/// has focus; the chords VS Code also reserves (ctrl+p, ctrl+shift+p, ctrl+b, ctrl+j,
/// ctrl+`, ctrl+k chords, ...) keep working.
pub fn add_default_bindings(k: &mut Keymap) {
    const W: &str = "terminalFocus";
    for (keys, command) in [
        ("ctrl+shift+c", "workbench.action.terminal.copySelection"),
        ("ctrl+insert", "workbench.action.terminal.copySelection"),
        ("ctrl+shift+v", "workbench.action.terminal.paste"),
        ("shift+insert", "workbench.action.terminal.paste"),
        ("shift+pageup", "workbench.action.terminal.scrollUpPage"),
        ("shift+pagedown", "workbench.action.terminal.scrollDownPage"),
        ("ctrl+home", "workbench.action.terminal.scrollToTop"),
        ("ctrl+end", "workbench.action.terminal.scrollToBottom"),
        ("ctrl+shift+up", "workbench.action.terminal.scrollUp"),
        ("ctrl+shift+down", "workbench.action.terminal.scrollDown"),
        ("ctrl+pageup", "workbench.action.terminal.focusPrevious"),
        ("ctrl+pagedown", "workbench.action.terminal.focusNext"),
        ("ctrl+f", "workbench.action.terminal.focusFind"),
    ] {
        // Ctrl+F is the shell's (and a terminal agent's) own key in a terminal chat: no find there in v1
        // so are Ctrl+PageUp / Ctrl+PageDown (the panel's tabs do not switch out of sight)
        let when = if matches!(keys, "ctrl+f" | "ctrl+pageup" | "ctrl+pagedown") { "terminalFocus && !chatTerminalFocus" } else { W };
        k.add(keys, command, when, Value::Null, false);
    }
    k.add("escape", "workbench.action.terminal.hideFind", "terminalFindFocus", Value::Null, false);
}

/// Commands the workbench keeps handling while the terminal has focus (VS Code's
/// `terminal.integrated.commandsToSkipShell`). Every other chord belongs to the shell, so
/// ctrl+w, ctrl+r, ctrl+t, f4, alt+arrows, escape ... reach the pty. Every
/// `workbench.action.terminal.*` command is implicitly on the list. The user setting
/// `terminal.integrated.commandsToSkipShell` adds ids, and `-id` removes one.
pub const DEFAULT_COMMANDS_TO_SKIP_SHELL: &[&str] = &[
    "workbench.action.quickOpen",
    "workbench.action.showCommands",
    "workbench.action.toggleSidebarVisibility",
    "workbench.action.togglePanel",
    "workbench.view.explorer",
    "workbench.view.search",
    "workbench.view.scm",
    "workbench.view.extensions",
    "workbench.actions.view.problems",
    "workbench.action.output.toggleOutput",
    "workbench.action.focusSideBar",
    "workbench.action.focusNextPart",
    "workbench.action.focusPreviousPart",
    "workbench.action.focusFirstEditorGroup",
    "workbench.action.focusSecondEditorGroup",
    "workbench.action.focusThirdEditorGroup",
    "workbench.action.focusLeftGroup",
    "workbench.action.focusRightGroup",
    "workbench.action.nextEditor",
    "workbench.action.previousEditor",
    "workbench.action.openNextRecentlyUsedEditorInGroup",
    "workbench.action.openPreviousRecentlyUsedEditorInGroup",
    "workbench.action.zoomIn",
    "workbench.action.zoomOut",
    "workbench.action.zoomReset",
    "workbench.action.quit",
    "workbench.action.selectTheme",
    "workbench.action.openGlobalKeybindingsFile",
    "workbench.action.openSettingsJson",
];

/// The effective skip-shell predicate (defaults + the trust-aware setting).
pub fn skip_shell_filter(wb: &Workbench) -> impl Fn(&str) -> bool + use<> {
    let mut extra: Vec<String> = Vec::new();
    let mut removed: Vec<String> = Vec::new();
    if let Some(a) = wb.settings.value("terminal.integrated.commandsToSkipShell").as_array() {
        for v in a.iter().filter_map(Value::as_str) {
            match v.strip_prefix('-') {
                Some(r) => removed.push(r.to_string()),
                None => extra.push(v.to_string()),
            }
        }
    }
    move |cmd: &str| {
        if removed.iter().any(|r| r == cmd) {
            return false;
        }
        cmd.starts_with("workbench.action.terminal.") || DEFAULT_COMMANDS_TO_SKIP_SHELL.contains(&cmd) || extra.iter().any(|e| e == cmd)
    }
}

/// Plain text of the active terminal's viewport (scripted tests). Includes the exit
/// banner when the process ended with a non-zero code.
pub fn screen_text(wb: &mut Workbench) -> Option<String> {
    with_view(wb, |v, _| {
        let t = v.active_tab()?;
        t.surface.snapshot();
        let mut text = t.surface.screen_text();
        if let Some(code) = t.exited {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&format!("[Process exited with code {}]", code.unwrap_or(-1)));
        }
        Some(text)
    })
    .flatten()
}

/// Centre of viewport cell (`row`, `col`) of the active terminal in window coordinates
/// (scripted pixel assertions).
pub fn cell_center(wb: &mut Workbench, row: usize, col: usize) -> Option<ferrum_gfx::Point> {
    with_view(wb, |v, _| {
        let g = &v.geo;
        Some(ferrum_gfx::Point::new(g.origin.x + (col as f32 + 0.5) * g.cw, g.origin.y + (row as f32 + 0.5) * g.ch))
    })
    .flatten()
}

/// Drop every cached row (benchmarks: forces a full re-shape on the next paint).
pub fn invalidate_rows(wb: &mut Workbench) {
    with_view(wb, |v, _| v.invalidate_rows());
}

/// App quit: take every shell out of the view so they can be shut down concurrently
/// ([`Workbench::shutdown_services`]).
pub fn take_terminals(wb: &mut Workbench) -> Vec<crate::host::term::HostTerminal> {
    with_view(wb, |v, _| v.tabs.drain(..).map(|t| t.surface.term).collect()).unwrap_or_default()
}

/// Terminals with a shell (Agent Mode's title bar and dump-state: they keep running hidden).
pub fn running_count(wb: &mut Workbench) -> usize {
    with_view(wb, |v, _| v.tabs.len()).unwrap_or(0)
}

/// Close the terminal tab running task `tag` (counts as ended, as a closed tab does).
pub fn close_task(wb: &mut Workbench, cx: &mut Cx, tag: &str) {
    with_view(wb, |v, wb| {
        if let Some(i) = v.tabs.iter().position(|t| t.task.as_deref() == Some(tag)) {
            v.close_tab(i, wb, cx);
        }
    });
}

/// Terminal tabs that run a shell (not a command task such as a sign-in).
pub fn shell_count(wb: &mut Workbench) -> usize {
    with_view(wb, |v, _| v.tabs.iter().filter(|t| t.task.is_none() && t.exited.is_none()).count()).unwrap_or(0)
}

/// Hang up every shell and wait briefly for each to be reaped (sequential; tests and tools).
pub fn shutdown_all(wb: &mut Workbench) {
    for term in take_terminals(wb) {
        term.shutdown_blocking(Duration::from_millis(300));
    }
}

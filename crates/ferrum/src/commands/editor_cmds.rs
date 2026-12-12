//! Editor commands (cursor movement, editing, clipboard, find/replace).

use super::{Command, CommandRegistry};
use crate::editor::find::FindFocus;
use crate::workbench::{Focus, Workbench};
use ferrum_gfx::Cx;
use ferrum_text::commands as tc;
use ferrum_text::{Buffer, EditKind, Selection, SelectionSet};
use serde_json::Value;

type MoveFn = fn(&Buffer, &mut SelectionSet, bool);

fn mv(wb: &mut Workbench, f: MoveFn, select: bool) {
    wb.with_active(|v, d, m| {
        v.sel_history.push(v.sels.clone());
        if v.sel_history.len() > 50 {
            v.sel_history.remove(0);
        }
        v.end_affinity = None;
        f(&d.buffer, &mut v.sels, select);
        v.reveal(d, m, false);
    });
}

/// Movement by visual row (Up / Down / Home / End) when folds or word wrap change what
/// a row is; the logical command otherwise.
#[derive(Clone, Copy)]
enum VMove {
    Up,
    Down,
    Home,
    End,
}

fn vmv(wb: &mut Workbench, kind: VMove, logical: MoveFn, select: bool) {
    wb.with_active(|v, d, m| {
        v.sel_history.push(v.sels.clone());
        if v.sel_history.len() > 50 {
            v.sel_history.remove(0);
        }
        if v.identity_map() {
            v.end_affinity = None;
            logical(&d.buffer, &mut v.sels, select);
        } else {
            match kind {
                VMove::Up => v.move_vertical(&d.buffer, -1, select),
                VMove::Down => v.move_vertical(&d.buffer, 1, select),
                VMove::Home => v.move_home(&d.buffer, select),
                VMove::End => v.move_end(&d.buffer, select),
            }
        }
        v.reveal(d, m, false);
    });
}

fn reg_vmove(r: &mut CommandRegistry, id: &str, title: &str, kind: VMove, f: MoveFn, select: bool) {
    r.register(Command::new(id, title, move |wb, _cx, _a| vmv(wb, kind, f, select)).hidden());
}

fn reg_move(r: &mut CommandRegistry, id: &str, title: &str, f: MoveFn, select: bool) {
    r.register(Command::new(id, title, move |wb, _cx, _a| mv(wb, f, select)).hidden());
}

fn reg_edit(r: &mut CommandRegistry, id: &str, title: &str, f: fn(&mut Buffer, &mut SelectionSet)) {
    r.register(Command::new(id, title, move |wb, _cx, _a| {
        wb.edit_active(|b, s, _| f(b, s));
    }));
}

fn page(wb: &mut Workbench, down: bool, select: bool) {
    wb.with_active(|v, d, m| {
        let rows = v.page_rows(m);
        if !v.identity_map() {
            v.move_vertical(&d.buffer, if down { rows as i64 } else { -(rows as i64) }, select);
        } else if down {
            tc::page_down(&d.buffer, &mut v.sels, rows, select);
        } else {
            tc::page_up(&d.buffer, &mut v.sels, rows, select);
        }
        let lh = v.line_h(m);
        let max = v.max_scroll_y(d, m);
        let delta = rows as f32 * lh * if down { 1.0 } else { -1.0 };
        let t = (v.scroll.value() + delta).clamp(0.0, max);
        v.scroll.jump(t);
        v.reveal(d, m, false);
    });
}

fn scroll_lines(wb: &mut Workbench, lines: f32) {
    wb.with_active(|v, d, m| {
        let max = v.max_scroll_y(d, m);
        let t = (v.scroll.value() + lines * v.line_h(m)).clamp(0.0, max);
        v.scroll.jump(t);
    });
}

fn undo_redo(wb: &mut Workbench, redo: bool) {
    let m = wb.m;
    let res = (|| {
        let g = wb.groups.get_mut(wb.active_group)?;
        let v = g.active_view_mut()?;
        let d = wb.docs.get_mut(v.doc)?;
        if !d.is_ready() || d.read_only.is_some() {
            return None;
        }
        let r = if redo { d.buffer.redo() } else { d.buffer.undo() }?;
        match r.selections {
            Some(s) => v.sels = s,
            None => v.sels.map_through(&r.edits),
        }
        v.sels.clip(&d.buffer);
        v.reveal(d, &m, false);
        Some((v.doc, v.id, r.edits))
    })();
    if let Some((doc, vid, edits)) = res {
        wb.notify_edit(doc, Some(vid), &edits, crate::docs::bus::EditOrigin::User);
    }
}

fn copy(wb: &mut Workbench, cx: &mut Cx) {
    let Some((d, v)) = wb.active_doc_view() else { return };
    if !d.is_ready() {
        return;
    }
    let c = tc::copy(&d.buffer, &v.sels);
    if c.text.is_empty() {
        return;
    }
    cx.clipboard_set(c.text.clone());
    wb.last_copy = Some((c.text, c.whole_line));
}

fn cut(wb: &mut Workbench, cx: &mut Cx) {
    let mut out = None;
    wb.edit_active(|b, s, _| out = Some(tc::cut(b, s)));
    if let Some(c) = out
        && !c.text.is_empty()
    {
        cx.clipboard_set(c.text.clone());
        wb.last_copy = Some((c.text, c.whole_line));
    }
}

fn paste(wb: &mut Workbench, cx: &mut Cx) {
    let Some(text) = cx.clipboard_get() else { return };
    let whole = wb.last_copy.as_ref().is_some_and(|(t, w)| *w && *t == text);
    wb.edit_active(|b, s, _| tc::paste(b, s, &text, whole));
}

/// Insert a new line above every caret's line (ctrl+shift+enter).
fn insert_line_before(b: &mut Buffer, s: &mut SelectionSet) {
    let before = s.clone();
    let mut rows: Vec<u32> = s.iter().map(|x| b.row_of(x.head)).collect();
    rows.sort_unstable();
    rows.dedup();
    let edits: Vec<(std::ops::Range<usize>, String)> = rows
        .iter()
        .map(|&r| {
            let ls = b.line_start(r);
            (ls..ls, format!("{}\n", b.indent_of_line(r)))
        })
        .collect();
    let mut carets = Vec::new();
    let mut shift = 0usize;
    for (r, (range, text)) in rows.iter().zip(&edits) {
        let _ = r;
        carets.push(Selection::cursor(range.start + shift + text.len() - 1));
        shift += text.len();
    }
    b.edit_with_selections(&edits, EditKind::Other, &before);
    s.replace(carets, 0);
    s.clip(b);
    b.set_selections_after(s);
}

fn trim_trailing(b: &mut Buffer, s: &mut SelectionSet) {
    let before = s.clone();
    let mut edits = Vec::new();
    for row in 0..b.len_lines() as u32 {
        let line = b.line(row);
        let t = line.trim_end_matches([' ', '\t']).len();
        if t < line.len() {
            let ls = b.line_start(row);
            edits.push((ls + t..ls + line.len(), String::new()));
        }
    }
    if edits.is_empty() {
        return;
    }
    let te = b.edit_with_selections(&edits, EditKind::Other, &before);
    s.map_through(&te);
    s.clip(b);
    b.set_selections_after(s);
}

fn cursors_at_line_ends(b: &Buffer, s: &mut SelectionSet) {
    let mut v = Vec::new();
    for sel in s.iter() {
        let (a, e) = (b.row_of(sel.start()), b.row_of(sel.end()));
        for r in a..=e {
            v.push(Selection::cursor(b.line_end(r)));
        }
    }
    let n = v.len();
    s.replace(v, n.saturating_sub(1));
}

// ---------------------------------------------------------------- find

fn seed_find(wb: &mut Workbench) {
    let m = wb.m;
    wb.with_active(|v, d, _| {
        let p = v.sels.primary();
        let seed = if !p.is_empty() {
            let t = d.buffer.slice(p.range());
            (!t.contains('\n') && t.len() < 500).then(|| t.into_owned())
        } else {
            d.buffer.word_range_at(p.head).map(|r| d.buffer.slice(r).into_owned())
        };
        if let Some(sd) = seed {
            v.find.input.set_text(sd);
        }
        v.find.input.select_all();
        v.find.visible = true;
        v.find.set_focus(FindFocus::Find);
        let caret = v.sels.primary().start();
        v.find.invalidate();
        v.find.refresh(d, caret);
        v.find.sync_current(&v.sels);
        let _ = m;
    });
    wb.focus = Focus::Editor;
}

fn find_move(wb: &mut Workbench, forward: bool) {
    let visible = wb.active_view().is_some_and(|v| v.find.visible);
    if !visible {
        seed_find(wb);
    }
    wb.with_active(|v, d, m| {
        let p = v.sels.primary();
        v.find.refresh(d, p.start());
        let from = if forward { p.end() } else { p.start() };
        let i = if forward {
            // A match starting exactly at an empty caret counts as "next".
            let start = if p.is_empty() { from } else { from.max(p.start() + 1) };
            v.find.next_index(start, true)
        } else {
            v.find.next_index(from, false)
        };
        if let Some(i) = i {
            let r = v.find.matches[i].clone();
            v.sels.set_single(Selection::new(r.start, r.end));
            v.find.current = Some(i);
            v.reveal(d, m, false);
        }
    });
}

fn toggle_opt(wb: &mut Workbench, f: fn(&mut ferrum_text::SearchOptions)) {
    wb.with_active(|v, d, _| {
        f(&mut v.find.opts);
        let caret = v.sels.primary().start();
        v.find.refresh(d, caret);
        v.find.sync_current(&v.sels);
    });
}

fn replace_one(wb: &mut Workbench) {
    // Never act on a stale match list: bring it up to date with the text first.
    wb.with_active(|v, d, _| {
        if v.find.visible {
            let caret = v.sels.primary().start();
            v.find.refresh(d, caret);
        }
    });
    let Some((d, v)) = wb.active_doc_view() else { return };
    if !v.find.visible || v.find.query().is_empty() {
        return;
    }
    let (q, opts, rep) = (v.find.query().to_string(), v.find.opts, v.find.replace.text().to_string());
    let p = v.sels.primary();
    let is_match = v.find.matches.contains(&p.range());
    let _ = d;
    if is_match {
        wb.edit_active(|b, s, _| {
            let r = s.primary().range();
            if let Ok(Some(te)) = ferrum_text::replace_one(b, &q, opts, r, &rep)
                && let Some(e) = te.first()
            {
                s.set_single(Selection::cursor(e.new_end_byte));
            }
        });
    }
    find_move(wb, true);
}

fn replace_all(wb: &mut Workbench) {
    let Some((_, v)) = wb.active_doc_view() else { return };
    if v.find.query().is_empty() {
        return;
    }
    let (q, opts, rep) = (v.find.query().to_string(), v.find.opts, v.find.replace.text().to_string());
    let mut n = 0;
    wb.edit_active(|b, s, _| {
        if let Ok(te) = ferrum_text::replace_all(b, &q, opts, &rep) {
            n = te.len();
            s.map_through(&te);
            s.clip(b);
        }
    });
    if n > 0 {
        wb.toasts.push(crate::notify::Level::Info, &format!("Replaced {n} occurrence(s)."));
    }
}

pub fn register(r: &mut CommandRegistry) {
    // Movement.
    reg_move(r, "cursorLeft", "Cursor Left", tc::move_left, false);
    reg_move(r, "cursorRight", "Cursor Right", tc::move_right, false);
    reg_vmove(r, "cursorUp", "Cursor Up", VMove::Up, tc::move_up, false);
    reg_vmove(r, "cursorDown", "Cursor Down", VMove::Down, tc::move_down, false);
    reg_move(r, "cursorLeftSelect", "Cursor Left Select", tc::move_left, true);
    reg_move(r, "cursorRightSelect", "Cursor Right Select", tc::move_right, true);
    reg_vmove(r, "cursorUpSelect", "Cursor Up Select", VMove::Up, tc::move_up, true);
    reg_vmove(r, "cursorDownSelect", "Cursor Down Select", VMove::Down, tc::move_down, true);
    reg_move(r, "cursorWordLeft", "Cursor Word Left", tc::move_word_left, false);
    reg_move(r, "cursorWordRight", "Cursor Word Right", tc::move_word_right, false);
    reg_move(r, "cursorWordLeftSelect", "Cursor Word Left Select", tc::move_word_left, true);
    reg_move(r, "cursorWordRightSelect", "Cursor Word Right Select", tc::move_word_right, true);
    reg_vmove(r, "cursorHome", "Cursor Home", VMove::Home, tc::move_line_start, false);
    reg_vmove(r, "cursorEnd", "Cursor End", VMove::End, tc::move_line_end, false);
    reg_vmove(r, "cursorHomeSelect", "Cursor Home Select", VMove::Home, tc::move_line_start, true);
    reg_vmove(r, "cursorEndSelect", "Cursor End Select", VMove::End, tc::move_line_end, true);
    {
        use crate::workbench::folding::FoldCmd;
        let folds: [(&str, &str, FoldCmd); 11] = [
            ("editor.fold", "Fold", FoldCmd::Fold),
            ("editor.unfold", "Unfold", FoldCmd::Unfold),
            ("editor.toggleFold", "Toggle Fold", FoldCmd::Toggle),
            ("editor.foldRecursively", "Fold Recursively", FoldCmd::FoldRecursive),
            ("editor.unfoldRecursively", "Unfold Recursively", FoldCmd::UnfoldRecursive),
            ("editor.foldAll", "Fold All", FoldCmd::FoldAll),
            ("editor.unfoldAll", "Unfold All", FoldCmd::UnfoldAll),
            ("editor.foldAllMarkerRegions", "Fold All Regions", FoldCmd::FoldRegions),
            ("editor.unfoldAllMarkerRegions", "Unfold All Regions", FoldCmd::UnfoldRegions),
            ("editor.foldAllBlockComments", "Fold All Block Comments", FoldCmd::FoldComments),
            ("editor.foldLevel1", "Fold Level 1", FoldCmd::FoldLevel(1)),
        ];
        for (id, title, cmd) in folds {
            r.register(Command::new(id, title, move |wb, cx, _| wb.fold_command(cmd, cx)));
        }
        for n in 2..=7u32 {
            r.register(Command::new(&format!("editor.foldLevel{n}"), &format!("Fold Level {n}"), move |wb, cx, _| wb.fold_command(FoldCmd::FoldLevel(n), cx)));
        }
    }
    r.register(Command::new("editor.action.toggleWordWrap", "Toggle Word Wrap", |wb, _, _| {
        let mode = wb.active_doc_view().map(|(d, _)| crate::editor::paint_wrap_mode(&wb.editor, d));
        if let Some(mode) = mode
            && let Some(id) = wb.active_doc_id()
            && let Some(d) = wb.docs.get_mut(id)
        {
            if d.is_virtual() {
                return;
            }
            d.wrap_override = Some(mode == crate::workbench::WordWrap::Off);
        }
    }).category("View"));
    // VS Code's View > Appearance > Minimap: the user setting `editor.minimap.enabled`.
    r.register(Command::new("editor.action.toggleMinimap", "Toggle Minimap", |wb, cx, _| {
        let next = !wb.editor.minimap.enabled;
        if let Err(e) = wb.settings.set_user("editor.minimap.enabled", serde_json::Value::Bool(next)) {
            wb.notify(crate::notify::Level::Error, &format!("Could not update settings: {e:#}"));
            return;
        }
        wb.editor.minimap.enabled = next;
        cx.request_redraw();
    }).category("View"));
    reg_move(r, "cursorTop", "Cursor Top", tc::move_doc_start, false);
    reg_move(r, "cursorBottom", "Cursor Bottom", tc::move_doc_end, false);
    reg_move(r, "cursorTopSelect", "Cursor Top Select", tc::move_doc_start, true);
    reg_move(r, "cursorBottomSelect", "Cursor Bottom Select", tc::move_doc_end, true);
    r.register(Command::new("cursorPageUp", "Cursor Page Up", |wb, _, _| page(wb, false, false)).hidden());
    r.register(Command::new("cursorPageDown", "Cursor Page Down", |wb, _, _| page(wb, true, false)).hidden());
    r.register(Command::new("cursorPageUpSelect", "Cursor Page Up Select", |wb, _, _| page(wb, false, true)).hidden());
    r.register(Command::new("cursorPageDownSelect", "Cursor Page Down Select", |wb, _, _| page(wb, true, true)).hidden());
    r.register(Command::new("scrollLineUp", "Scroll Line Up", |wb, _, _| scroll_lines(wb, -1.0)).hidden());
    r.register(Command::new("scrollLineDown", "Scroll Line Down", |wb, _, _| scroll_lines(wb, 1.0)).hidden());
    r.register(Command::new("scrollPageUp", "Scroll Page Up", |wb, _, _| {
        let n = wb.active_view().map(|v| v.page_rows(&wb.m)).unwrap_or(1) as f32;
        scroll_lines(wb, -n)
    }).hidden());
    r.register(Command::new("scrollPageDown", "Scroll Page Down", |wb, _, _| {
        let n = wb.active_view().map(|v| v.page_rows(&wb.m)).unwrap_or(1) as f32;
        scroll_lines(wb, n)
    }).hidden());
    r.register(Command::new("cursorUndo", "Cursor Undo", |wb, _, _| {
        wb.with_active(|v, d, m| {
            if let Some(s) = v.sel_history.pop() {
                v.sels = s;
                v.sels.clip(&d.buffer);
                v.reveal(d, m, false);
            }
        });
    }).hidden());
    // Selection.
    r.register(Command::new("editor.action.selectAll", "Select All", |wb, _, _| {
        wb.with_active(|v, d, _| tc::select_all(&d.buffer, &mut v.sels));
    }).category("Selection"));
    r.register(Command::new("expandLineSelection", "Expand Line Selection", |wb, _, _| {
        wb.with_active(|v, d, m| {
            tc::select_line(&d.buffer, &mut v.sels);
            v.reveal(d, m, false);
        });
    }).category("Selection"));
    r.register(Command::new("editor.action.addSelectionToNextFindMatch", "Add Selection To Next Find Match", |wb, _, _| {
        wb.with_active(|v, d, m| {
            tc::add_next_occurrence(&d.buffer, &mut v.sels);
            v.reveal(d, m, false);
        });
    }).category("Selection"));
    for (id, title) in [
        ("editor.action.selectHighlights", "Select All Occurrences of Find Match"),
        ("editor.action.changeAll", "Change All Occurrences"),
    ] {
        r.register(Command::new(id, title, |wb, _, _| {
            wb.with_active(|v, d, _| tc::select_all_occurrences(&d.buffer, &mut v.sels));
        }).category("Selection"));
    }
    r.register(Command::new("editor.action.insertCursorAbove", "Add Cursor Above", |wb, _, _| {
        wb.with_active(|v, d, m| {
            tc::add_cursor_above(&d.buffer, &mut v.sels);
            v.reveal(d, m, false);
        });
    }).category("Selection"));
    r.register(Command::new("editor.action.insertCursorBelow", "Add Cursor Below", |wb, _, _| {
        wb.with_active(|v, d, m| {
            tc::add_cursor_below(&d.buffer, &mut v.sels);
            v.reveal(d, m, false);
        });
    }).category("Selection"));
    r.register(Command::new("editor.action.insertCursorAtEndOfEachLineSelected", "Add Cursors to Line Ends", |wb, _, _| {
        wb.with_active(|v, d, _| cursors_at_line_ends(&d.buffer, &mut v.sels));
    }).category("Selection"));
    r.register(Command::new("cancelSelection", "Cancel Selection", |wb, _, _| {
        wb.with_active(|v, _, _| v.sels.update(|s| s.anchor = s.head));
    }).hidden());
    r.register(Command::new("removeSecondaryCursors", "Remove Secondary Cursors", |wb, _, _| {
        wb.with_active(|v, d, m| {
            v.sels.collapse_to_primary();
            v.reveal(d, m, false);
        });
    }).hidden());
    r.register(Command::new("editor.action.jumpToBracket", "Go to Bracket", |wb, _, _| {
        wb.with_active(|v, d, m| {
            let head = v.sels.primary().head;
            if let Some((a, b)) = d.buffer.matching_bracket(head) {
                let target = if a == head || a + 1 == head { b } else { a };
                v.sels.set_single(Selection::cursor(target));
                v.reveal(d, m, false);
            }
        });
    }).category("Go"));
    // Editing.
    r.register(Command::new("deleteLeft", "Delete Left", |wb, _, _| {
        wb.edit_active(tc::backspace);
    }).hidden());
    reg_edit(r, "deleteRight", "Delete Right", tc::delete_forward);
    reg_edit(r, "deleteWordLeft", "Delete Word Left", tc::delete_word_left);
    reg_edit(r, "deleteWordRight", "Delete Word Right", tc::delete_word_right);
    r.register(Command::new("editor.action.insertNewline", "Insert Newline", |wb, _, _| {
        wb.edit_active(tc::newline);
    }).hidden());
    reg_edit(r, "tab", "Tab", tc::tab);
    reg_edit(r, "outdent", "Outdent", tc::outdent_lines);
    reg_edit(r, "editor.action.indentLines", "Indent Line", tc::indent_lines);
    reg_edit(r, "editor.action.outdentLines", "Outdent Line", tc::outdent_lines);
    r.register(Command::new("editor.action.insertLineAfter", "Insert Line Below", |wb, _, _| {
        wb.edit_active(|b, s, c| {
            tc::move_line_end(b, s, false);
            tc::newline(b, s, c);
        });
    }));
    reg_edit(r, "editor.action.insertLineBefore", "Insert Line Above", insert_line_before);
    reg_edit(r, "editor.action.deleteLines", "Delete Line", tc::delete_line);
    reg_edit(r, "editor.action.joinLines", "Join Lines", tc::join_lines);
    r.register(Command::new("editor.action.moveLinesUpAction", "Move Line Up", |wb, _, _| {
        wb.edit_active(|b, s, _| tc::move_lines(b, s, false));
    }));
    r.register(Command::new("editor.action.moveLinesDownAction", "Move Line Down", |wb, _, _| {
        wb.edit_active(|b, s, _| tc::move_lines(b, s, true));
    }));
    r.register(Command::new("editor.action.copyLinesUpAction", "Copy Line Up", |wb, _, _| {
        wb.edit_active(|b, s, _| tc::duplicate_lines(b, s, false));
    }));
    r.register(Command::new("editor.action.copyLinesDownAction", "Copy Line Down", |wb, _, _| {
        wb.edit_active(|b, s, _| tc::duplicate_lines(b, s, true));
    }));
    r.register(Command::new("editor.action.trimTrailingWhitespace", "Trim Trailing Whitespace", |wb, _, _| {
        wb.edit_active(|b, s, _| trim_trailing(b, s));
    }));
    for (id, title) in [
        ("editor.action.commentLine", "Toggle Line Comment"),
        ("editor.action.addCommentLine", "Add Line Comment"),
        ("editor.action.removeCommentLine", "Remove Line Comment"),
    ] {
        r.register(Command::new(id, title, |wb, _, _| {
            let Some((d, _)) = wb.active_doc_view() else { return };
            let lang = d.language;
            match (lang.line_comment, lang.block_comment) {
                (Some(p), _) => {
                    wb.edit_active(|b, s, _| tc::toggle_line_comment(b, s, p));
                }
                (None, Some((o, c))) => {
                    wb.edit_active(|b, s, _| tc::toggle_block_comment(b, s, o, c));
                }
                _ => {}
            }
        }));
    }
    r.register(Command::new("editor.action.blockComment", "Toggle Block Comment", |wb, _, _| {
        let Some((d, _)) = wb.active_doc_view() else { return };
        let lang = d.language;
        if let Some((o, c)) = lang.block_comment {
            wb.edit_active(|b, s, _| tc::toggle_block_comment(b, s, o, c));
        } else if let Some(p) = lang.line_comment {
            wb.edit_active(|b, s, _| tc::toggle_line_comment(b, s, p));
        }
    }));
    r.register(Command::new("undo", "Undo", |wb, _, _| undo_redo(wb, false)).category("Edit"));
    r.register(Command::new("redo", "Redo", |wb, _, _| undo_redo(wb, true)).category("Edit"));
    r.register(Command::new("editor.action.clipboardCopyAction", "Copy", |wb, cx, _| copy(wb, cx)).category("Edit"));
    r.register(Command::new("editor.action.clipboardCutAction", "Cut", |wb, cx, _| cut(wb, cx)).category("Edit"));
    r.register(Command::new("editor.action.clipboardPasteAction", "Paste", |wb, cx, _| paste(wb, cx)).category("Edit"));
    r.register(Command::new("type", "Type", |wb, _, a| {
        if let Some(t) = a.get("text").and_then(Value::as_str) {
            wb.type_text(t);
        }
    }).hidden());
    // Find / replace.
    r.register(Command::new("actions.find", "Find", |wb, _, _| seed_find(wb)).category("Edit"));
    r.register(Command::new("editor.action.startFindReplaceAction", "Replace", |wb, _, _| {
        seed_find(wb);
        if let Some(v) = wb.active_view_mut() {
            v.find.replace_visible = true;
        }
    }).category("Edit"));
    r.register(Command::new("editor.action.toggleFindReplace", "Toggle Replace", |wb, _, _| {
        if let Some(v) = wb.active_view_mut() {
            v.find.replace_visible = !v.find.replace_visible;
            v.find.set_focus(if v.find.replace_visible { FindFocus::Replace } else { FindFocus::Find });
        }
    }).hidden());
    r.register(Command::new("editor.action.nextMatchFindAction", "Find Next", |wb, _, _| find_move(wb, true)).category("Edit"));
    r.register(Command::new("editor.action.previousMatchFindAction", "Find Previous", |wb, _, _| find_move(wb, false)).category("Edit"));
    r.register(Command::new("closeFindWidget", "Close Find Widget", |wb, _, _| {
        if let Some(v) = wb.active_view_mut() {
            v.find.visible = false;
            v.find.set_focus(FindFocus::None);
            v.find.matches.clear();
            v.find.invalidate();
        }
    }).hidden());
    r.register(Command::new("toggleFindCaseSensitive", "Toggle Match Case", |wb, _, _| {
        toggle_opt(wb, |o| o.case_sensitive = !o.case_sensitive)
    }).hidden());
    r.register(Command::new("toggleFindWholeWord", "Toggle Match Whole Word", |wb, _, _| {
        toggle_opt(wb, |o| o.whole_word = !o.whole_word)
    }).hidden());
    r.register(Command::new("toggleFindRegex", "Toggle Use Regular Expression", |wb, _, _| {
        toggle_opt(wb, |o| o.regex = !o.regex)
    }).hidden());
    r.register(Command::new("editor.action.replaceOne", "Replace", |wb, _, _| replace_one(wb)).hidden());
    r.register(Command::new("editor.action.replaceAll", "Replace All", |wb, _, _| replace_all(wb)).category("Edit"));
    r.register(Command::new("editor.action.selectAllMatches", "Select All Matches", |wb, _, _| {
        wb.with_active(|v, d, _| {
            v.find.refresh(d, v.sels.primary().start());
            if !v.find.matches.is_empty() {
                let sels: Vec<Selection> = v.find.matches.iter().map(|r| Selection::new(r.start, r.end)).collect();
                v.sels = SelectionSet::from_vec(sels, 0);
                v.find.visible = false;
                v.find.set_focus(FindFocus::None);
            }
        });
    }).hidden());
}

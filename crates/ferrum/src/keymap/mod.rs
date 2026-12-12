//! Keybindings: VS Code defaults, chords, `when` contexts and user overrides from
//! `~/.config/ferrum/keybindings.json` (JSONC, VS Code format, `-command` removal).

mod defaults;
pub mod when;

pub use when::{ContextKeys, When};

use ferrum_gfx::{Key, Keystroke};
use serde_json::Value;
use std::path::Path;

/// One keybinding.
#[derive(Clone, Debug)]
pub struct Binding {
    pub keys: Vec<Keystroke>,
    pub command: String,
    pub when: When,
    pub when_src: String,
    pub args: Value,
    pub user: bool,
}

/// Result of feeding a keystroke to the keymap.
#[derive(Clone, Debug, PartialEq)]
pub enum Resolution {
    /// No binding; deliver the key to the focused component.
    None,
    /// The keystroke starts (or continues) a chord; wait for the next key.
    Pending,
    /// Run this command with these args.
    Command(String, Value),
    /// A chord was started but the second key matched nothing.
    ChordFailed,
}

#[derive(Clone, Debug, Default)]
pub struct Keymap {
    bindings: Vec<Binding>,
    /// The platform's own defaults (`defaults::WINDOWS_BINDINGS` on Windows): shown as the
    /// primary key of their command, as VS Code does (Go Back is Alt+LeftArrow on Windows,
    /// Ctrl+Alt+- on Linux).
    platform_primary: Vec<(String, Vec<Keystroke>)>,
    /// Problem with the user keybindings file, if any.
    pub load_error: Option<String>,
}

impl Keymap {
    /// The built-in defaults only.
    pub fn with_defaults() -> Keymap {
        Keymap::with_defaults_for(cfg!(windows))
    }

    /// The defaults of Windows (`windows`) or of Linux / macOS.
    pub fn with_defaults_for(windows: bool) -> Keymap {
        let mut k = Keymap::default();
        let platform: &[(&str, &str, &str)] = if windows { defaults::WINDOWS_BINDINGS } else { &[] };
        for (keys, cmd, when) in defaults::DEFAULT_BINDINGS.iter() {
            k.add(keys, cmd, when, Value::Null, false);
        }
        for (keys, cmd, when) in platform {
            if k.add(keys, cmd, when, Value::Null, false)
                && let Some(b) = k.bindings.last()
            {
                k.platform_primary.push((cmd.to_string(), b.keys.clone()));
            }
        }
        crate::terminal::add_default_bindings(&mut k);
        k
    }

    /// Defaults + the user's keybindings file (missing file = defaults only).
    pub fn load(user_file: &Path) -> Keymap {
        let mut k = Keymap::with_defaults();
        // Regular file within the size cap only (a FIFO / device here must not hang startup).
        match ferrum_workspace::safe_read::read_optional(user_file, &ferrum_workspace::safe_read::ReadPolicy::config()) {
            Ok(Some(text)) => {
                if let Err(e) = k.apply_user_json(&text) {
                    log::warn!("{}: {e}", user_file.display());
                    k.load_error = Some(e);
                }
            }
            Ok(None) => {}
            Err(e) => k.load_error = Some(format!("{}: {e}", user_file.display())),
        }
        k
    }

    /// Add one binding. Invalid keys / when clauses are logged and skipped.
    pub fn add(&mut self, keys: &str, command: &str, when: &str, args: Value, user: bool) -> bool {
        let Ok(seq) = Keystroke::parse_sequence(keys) else {
            log::warn!("invalid keybinding {keys:?} for {command}");
            return false;
        };
        let w = match When::parse(when) {
            Ok(w) => w,
            Err(e) => {
                log::warn!("invalid when clause for {command}: {e}");
                return false;
            }
        };
        self.bindings.push(Binding {
            keys: seq,
            command: command.to_string(),
            when: w,
            when_src: when.to_string(),
            args,
            user,
        });
        true
    }

    /// Apply a VS Code `keybindings.json` document.
    pub fn apply_user_json(&mut self, text: &str) -> Result<(), String> {
        let v = ferrum_workspace::settings::parse_jsonc(text).map_err(|e| e.to_string())?;
        let arr = match v {
            Value::Array(a) => a,
            Value::Object(o) if o.is_empty() => Vec::new(),
            _ => return Err("keybindings.json must contain an array".into()),
        };
        for item in arr {
            let Some(obj) = item.as_object() else { continue };
            let key = obj.get("key").and_then(Value::as_str).unwrap_or("");
            let command = obj.get("command").and_then(Value::as_str).unwrap_or("");
            let when = obj.get("when").and_then(Value::as_str).unwrap_or("");
            let args = obj.get("args").cloned().unwrap_or(Value::Null);
            if let Some(removed) = command.strip_prefix('-') {
                let keys = Keystroke::parse_sequence(key).ok();
                self.bindings.retain(|b| {
                    let same_cmd = b.command == removed;
                    let same_key = keys.as_ref().is_none_or(|k| *k == b.keys);
                    let same_when = when.is_empty() || b.when_src == when;
                    !(same_cmd && same_key && same_when)
                });
            } else if !command.is_empty() && !key.is_empty() {
                self.add(key, command, when, args, true);
            }
        }
        Ok(())
    }

    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }

    /// Resolve `ks` given the keys already pressed in a pending chord.
    pub fn resolve(&self, pending: &[Keystroke], ks: Keystroke, ctx: &ContextKeys) -> Resolution {
        self.resolve_filtered(pending, ks, ctx, &|_| true)
    }

    /// Like [`Keymap::resolve`] but only bindings whose command passes `allow` take part
    /// (the terminal uses this: while it has focus only commands on its skip-shell list
    /// are handled by the workbench, everything else belongs to the shell).
    pub fn resolve_filtered(&self, pending: &[Keystroke], ks: Keystroke, ctx: &ContextKeys, allow: &dyn Fn(&str) -> bool) -> Resolution {
        if ks.key.is_modifier() || ks.key == Key::Unknown {
            return if pending.is_empty() {
                Resolution::None
            } else {
                Resolution::Pending
            };
        }
        let mut seq: Vec<Keystroke> = pending.to_vec();
        seq.push(ks);
        let n = seq.len();
        // A longer chord with this prefix takes precedence (VS Code behaviour).
        let prefix = self
            .bindings
            .iter()
            .any(|b| b.keys.len() > n && b.keys[..n] == seq[..] && allow(&b.command) && b.when.eval(ctx));
        if prefix {
            return Resolution::Pending;
        }
        for b in self.bindings.iter().rev() {
            if b.keys == seq && allow(&b.command) && b.when.eval(ctx) {
                return Resolution::Command(b.command.clone(), b.args.clone());
            }
        }
        if pending.is_empty() {
            Resolution::None
        } else {
            Resolution::ChordFailed
        }
    }

    /// Like `label_for`, but the default binding whose `when` mentions `ctx` comes before the
    /// command's first one (the key that works in a field: Enter in the find box, not F3).
    /// A user binding still wins.
    pub fn label_in(&self, command: &str, ctx: &str) -> Option<String> {
        if self.bindings.iter().any(|b| b.user && b.command == command) {
            return self.label_for(command);
        }
        match self.bindings.iter().find(|b| b.command == command && b.when_src.contains(ctx)) {
            Some(b) => Some(format_label(&b.keys)),
            None => self.label_for(command),
        }
    }

    /// Display label of the effective binding for `command` (e.g. `Ctrl+Shift+P`).
    pub fn label_for(&self, command: &str) -> Option<String> {
        // Prefer user bindings, then the platform's own default, then the first default
        // (VS Code shows the primary one).
        let platform = self.platform_primary.iter().find(|(c, _)| c == command).map(|(_, k)| k);
        let b = self
            .bindings
            .iter()
            .rev()
            .find(|b| b.user && b.command == command)
            .or_else(|| platform.and_then(|k| self.bindings.iter().find(|b| !b.user && b.command == command && &b.keys == k)))
            .or_else(|| self.bindings.iter().find(|b| b.command == command))?;
        Some(format_label(&b.keys))
    }
}

/// `ctrl+shift+p` -> `Ctrl+Shift+P`; chords separated by a space.
pub fn format_label(keys: &[Keystroke]) -> String {
    keys.iter()
        .map(|k| {
            let mut s = String::new();
            if k.mods.ctrl {
                s.push_str("Ctrl+");
            }
            if k.mods.shift {
                s.push_str("Shift+");
            }
            if k.mods.alt {
                s.push_str("Alt+");
            }
            if k.mods.meta {
                s.push_str("Super+");
            }
            s.push_str(&key_label(k.key));
            s
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn key_label(k: Key) -> String {
    match k {
        Key::Char(c) => c.to_uppercase().collect(),
        Key::Up => "UpArrow".into(),
        Key::Down => "DownArrow".into(),
        Key::Left => "LeftArrow".into(),
        Key::Right => "RightArrow".into(),
        Key::PageUp => "PageUp".into(),
        Key::PageDown => "PageDown".into(),
        Key::F(n) => format!("F{n}"),
        other => {
            let n = other.name();
            let mut c = n.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => n,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_gfx::Modifiers;

    fn ks(s: &str) -> Keystroke {
        Keystroke::parse(s).unwrap()
    }

    #[test]
    fn chords_and_when() {
        let k = Keymap::with_defaults();
        let mut ctx = ContextKeys::new();
        assert_eq!(
            k.resolve(&[], ks("ctrl+shift+p"), &ctx),
            Resolution::Command("workbench.action.showCommands".into(), Value::Null)
        );
        assert_eq!(k.resolve(&[], ks("ctrl+k"), &ctx), Resolution::Pending);
        assert_eq!(
            k.resolve(&[ks("ctrl+k")], ks("ctrl+s"), &ctx),
            Resolution::Command("workbench.action.openGlobalKeybindingsFile".into(), Value::Null)
        );
        assert_eq!(k.resolve(&[ks("ctrl+k")], ks("ctrl+9"), &ctx), Resolution::ChordFailed);
        // `when` gating: ctrl+d only with editor focus.
        assert_eq!(k.resolve(&[], ks("ctrl+d"), &ctx), Resolution::None);
        ctx.set("editorFocus", true);
        assert!(matches!(k.resolve(&[], ks("ctrl+d"), &ctx), Resolution::Command(c, _) if c == "editor.action.addSelectionToNextFindMatch"));
        // escape: removeSecondaryCursors (later) wins over cancelSelection when both apply.
        ctx.set("textInputFocus", true);
        ctx.set("editorHasSelection", true);
        ctx.set("editorHasMultipleSelections", true);
        assert!(matches!(k.resolve(&[], ks("escape"), &ctx), Resolution::Command(c, _) if c == "removeSecondaryCursors"));
        ctx.set("editorHasMultipleSelections", false);
        assert!(matches!(k.resolve(&[], ks("escape"), &ctx), Resolution::Command(c, _) if c == "cancelSelection"));
        let _ = Modifiers::NONE;
    }

    #[test]
    fn user_overrides() {
        let mut k = Keymap::with_defaults();
        k.apply_user_json(
            r#"// comment
            [
              { "key": "ctrl+shift+p", "command": "-workbench.action.showCommands" },
              { "key": "ctrl+alt+p", "command": "workbench.action.showCommands" },
              { "key": "ctrl+k ctrl+k", "command": "workbench.action.togglePanel", "when": "!inputFocus" },
            ]"#,
        )
        .unwrap();
        let ctx = ContextKeys::new();
        assert_eq!(k.resolve(&[], ks("ctrl+shift+p"), &ctx), Resolution::None);
        assert!(matches!(k.resolve(&[], ks("ctrl+alt+p"), &ctx), Resolution::Command(c, _) if c == "workbench.action.showCommands"));
        assert!(matches!(k.resolve(&[ks("ctrl+k")], ks("ctrl+k"), &ctx), Resolution::Command(c, _) if c == "workbench.action.togglePanel"));
        assert_eq!(k.label_for("workbench.action.showCommands").as_deref(), Some("Ctrl+Alt+P"));
        // F1 still works.
        assert!(matches!(k.resolve(&[], ks("f1"), &ctx), Resolution::Command(..)));
    }

    #[test]
    fn labels() {
        assert_eq!(format_label(&Keystroke::parse_sequence("ctrl+k ctrl+s").unwrap()), "Ctrl+K Ctrl+S");
        assert_eq!(format_label(&[ks("shift+alt+down")]), "Shift+Alt+DownArrow");
        assert_eq!(format_label(&[ks("f1")]), "F1");
        assert_eq!(format_label(&[ks("ctrl+pagedown")]), "Ctrl+PageDown");
    }
}

#[cfg(test)]
mod self_check {
    //! The default keymap must not bind one chord to two different commands in contexts that
    //! can hold at the same time, unless the overlap is a deliberate, commented override
    //! (later bindings win).
    use super::*;
    use std::collections::BTreeSet;

    /// `a` is only ever true together with `b`.
    const IMPLIES: &[(&str, &str)] = &[
        ("editorTextFocus", "editorFocus"),
        ("textInputFocus", "editorFocus"),
        ("editorTextFocus", "textInputFocus"),
        ("textInputFocus", "editorTextFocus"),
        ("findInputFocussed", "editorFocus"),
        ("replaceInputFocussed", "editorFocus"),
        ("findInputFocussed", "inputFocus"),
        ("replaceInputFocussed", "inputFocus"),
        ("editorFocus", "editorIsOpen"),
        ("findWidgetVisible", "editorIsOpen"),
        ("terminalFocus", "panelFocus"),
        ("terminalFindFocus", "terminalFocus"),
        ("terminalFindFocus", "inputFocus"),
        ("listFocus", "sideBarFocus"),
        ("filesExplorerFocus", "listFocus"),
        ("searchViewletFocus", "sideBarFocus"),
        ("searchInputBoxFocus", "searchViewletFocus"),
        ("searchInputBoxFocus", "inputFocus"),
        ("replaceInputBoxFocus", "searchInputBoxFocus"),
        ("searchResultsFocus", "searchViewletFocus"),
        ("scmInputFocus", "sideBarFocus"),
        ("scmInputFocus", "inputFocus"),
        ("scmListFocus", "sideBarFocus"),
        ("problemsViewFocus", "panelFocus"),
        ("hasNextTabstop", "inSnippetMode"),
        ("hasPrevTabstop", "inSnippetMode"),
        ("suggestWidgetVisible", "editorFocus"),
        ("parameterHintsVisible", "editorFocus"),
        ("renameInputVisible", "editorFocus"),
        ("inSnippetMode", "editorFocus"),
        ("chatFocus", "auxiliaryBarFocus"),
        ("chatInputFocus", "chatFocus"),
        // a terminal chat's terminal has the keys; `terminalFocus` is set with it too (the
        // skip-shell rule applies), which `terminalFocus => panelFocus` above does not describe
        ("chatTerminalFocus", "chatFocus"),
        ("inlineChatVisible", "editorFocus"),
    ];

    /// At most one of each group is true at a time (focus lives in one place).
    const EXCLUSIVE: &[&[&str]] = &[
        &["editorFocus", "sideBarFocus", "panelFocus", "auxiliaryBarFocus", "inQuickOpen", "modalOpen", "menuOpen"],
        &["editorTextFocus", "findInputFocussed", "replaceInputFocussed"],
        &["listFocus", "inputFocus"],
        &["filesExplorerFocus", "searchViewletFocus", "scmListFocus", "scmInputFocus"],
    ];

    /// Deliberate overlaps: (chord, [commands]). Resolution is "last binding wins", which is
    /// the intended precedence for each.
    const EXCEPTIONS: &[(&str, &[&str], &str)] = &[
        (
            "escape",
            &["cancelSelection", "removeSecondaryCursors", "leaveSnippet", "closeFindWidget", "closeParameterHints"],
            "Escape peels one layer per press: parameter hints, then the find widget, then the snippet \
             session, then selection / extra cursors (the order of the entries is the precedence)",
        ),
        ("tab", &["tab", "jumpToNextSnippetPlaceholder"], "inside a snippet session Tab jumps to the next tab stop (the later entry wins)"),
        ("shift+tab", &["outdent", "jumpToPrevSnippetPlaceholder"], "inside a snippet session Shift+Tab jumps back (the later entry wins)"),
        ("ctrl+f", &["actions.find", "workbench.action.terminal.focusFind"], "terminal entries come later and win under terminalFocus"),
        ("ctrl+home", &["cursorTop", "workbench.action.terminal.scrollToTop"], "terminal entries come later and win under terminalFocus"),
        ("ctrl+end", &["cursorBottom", "workbench.action.terminal.scrollToBottom"], "terminal entries come later and win under terminalFocus"),
        ("ctrl+insert", &["editor.action.clipboardCopyAction", "workbench.action.terminal.copySelection"], "terminal entry wins under terminalFocus"),
        ("shift+insert", &["editor.action.clipboardPasteAction", "workbench.action.terminal.paste"], "terminal entry wins under terminalFocus"),
        ("shift+pageup", &["cursorPageUpSelect", "workbench.action.terminal.scrollUpPage"], "terminal entry wins under terminalFocus"),
        ("shift+pagedown", &["cursorPageDownSelect", "workbench.action.terminal.scrollDownPage"], "terminal entry wins under terminalFocus"),
        ("ctrl+shift+up", &["editor.action.insertCursorAbove", "workbench.action.terminal.scrollUp"], "terminal entry wins under terminalFocus"),
        ("ctrl+shift+down", &["editor.action.insertCursorBelow", "workbench.action.terminal.scrollDown"], "terminal entry wins under terminalFocus"),
        ("ctrl+pageup", &["workbench.action.previousEditor", "workbench.action.terminal.focusPrevious"], "terminal entry wins under terminalFocus"),
        ("ctrl+pagedown", &["workbench.action.nextEditor", "workbench.action.terminal.focusNext"], "terminal entry wins under terminalFocus"),
        ("ctrl+i", &["editor.action.triggerSuggest", "inlineChat.start"], "VS Code: with a chat provider Ctrl+I starts inline chat (the later entry wins); Ctrl+Space still triggers suggestions"),
        ("ctrl+n", &["workbench.action.files.newUntitledFile", "ferrum.agentMode.newChat"], "Agent Mode has no editor: its entry comes later and wins under ferrumAgentMode"),
        ("ctrl+shift+n", &["workbench.action.newWindow", "ferrum.agentMode.newChatNoProject"], "Agent Mode's entry comes later and wins under ferrumAgentMode"),
        ("ctrl+tab", &["workbench.action.openNextRecentlyUsedEditorInGroup", "ferrum.agentMode.nextChat"], "Agent Mode has no tabs: its entry wins under ferrumAgentMode"),
        ("ctrl+shift+tab", &["workbench.action.openPreviousRecentlyUsedEditorInGroup", "ferrum.agentMode.previousChat"], "Agent Mode has no tabs: its entry wins under ferrumAgentMode"),
    ];

    fn atoms(w: &When, out: &mut BTreeSet<String>) {
        match w {
            When::True | When::False => {}
            When::Key(k) => {
                out.insert(k.clone());
            }
            When::Not(e) => atoms(e, out),
            When::And(a, b) | When::Or(a, b) => {
                atoms(a, out);
                atoms(b, out);
            }
            When::Eq(k, v) | When::Ne(k, v) => {
                out.insert(format!("{k}=={v}"));
            }
        }
    }

    fn eval(w: &When, f: &dyn Fn(&str) -> bool) -> bool {
        match w {
            When::True => true,
            When::False => false,
            When::Key(k) => f(k),
            When::Not(e) => !eval(e, f),
            When::And(a, b) => eval(a, f) && eval(b, f),
            When::Or(a, b) => eval(a, f) || eval(b, f),
            When::Eq(k, v) => f(&format!("{k}=={v}")),
            When::Ne(k, v) => !f(&format!("{k}=={v}")),
        }
    }

    /// Can `a` and `b` both hold in one reachable context? Atoms the clauses mention are
    /// enumerated; implications are closed over (a true atom makes its parents true), then
    /// the exclusive groups and the editor-focus rule are checked on the closed set.
    fn can_overlap(a: &When, b: &When) -> bool {
        let mut set = BTreeSet::new();
        atoms(a, &mut set);
        atoms(b, &mut set);
        let names: Vec<String> = set.into_iter().collect();
        assert!(names.len() <= 16, "when clauses too large for the self-check: {names:?}");
        'assign: for bits in 0u32..(1 << names.len()) {
            let mut truth: BTreeSet<&str> = names.iter().enumerate().filter(|(i, _)| bits & (1 << i) != 0).map(|(_, n)| n.as_str()).collect();
            loop {
                let before = truth.len();
                for (x, y) in IMPLIES {
                    if truth.contains(x) {
                        truth.insert(y);
                    }
                }
                if truth.len() == before {
                    break;
                }
            }
            // An atom the clauses require false must not be forced true by the closure.
            let mentioned_false = |n: &str| names.iter().any(|m| m == n);
            for n in &names {
                let wanted_true = bits & (1 << names.iter().position(|m| m == n).unwrap_or(0)) != 0;
                if !wanted_true && truth.contains(n.as_str()) && mentioned_false(n) {
                    continue 'assign;
                }
            }
            for g in EXCLUSIVE {
                if g.iter().filter(|k| truth.contains(*k)).count() > 1 {
                    continue 'assign;
                }
            }
            // With the editor focused, the text is focused unless an input (find) has focus.
            if truth.contains("editorFocus") && !truth.contains("editorTextFocus") && !truth.contains("inputFocus") && !truth.contains("terminalFocus") {
                // Only reachable context keys: editorFocus without text focus means find has it.
                // (Clauses that name editorTextFocus false and inputFocus false cannot both hold.)
                if names.iter().any(|n| n == "editorTextFocus" || n == "inputFocus") {
                    continue 'assign;
                }
            }
            let get = |k: &str| truth.contains(k);
            if eval(a, &get) && eval(b, &get) {
                return true;
            }
        }
        false
    }

    #[test]
    fn default_bindings_do_not_conflict_unintentionally() {
        let k = Keymap::with_defaults();
        let bs = k.bindings();
        let mut problems = Vec::new();
        for (i, a) in bs.iter().enumerate() {
            for b in &bs[i + 1..] {
                if a.keys != b.keys || a.command == b.command || !can_overlap(&a.when, &b.when) {
                    continue;
                }
                let chord = format_label(&a.keys).to_lowercase().replace("uparrow", "up");
                let allowed = EXCEPTIONS.iter().any(|(c, cmds, _)| {
                    chord_matches(c, &a.keys) && cmds.contains(&a.command.as_str()) && cmds.contains(&b.command.as_str())
                });
                if !allowed {
                    problems.push(format!("{chord}: `{}` [{}] vs `{}` [{}]", a.command, a.when_src, b.command, b.when_src));
                }
            }
        }
        assert!(problems.is_empty(), "keybinding conflicts (add a commented exception only if intended):\n{}", problems.join("\n"));
    }

    fn chord_matches(spec: &str, keys: &[Keystroke]) -> bool {
        Keystroke::parse_sequence(spec).is_ok_and(|s| s == keys)
    }

    #[test]
    fn exceptions_are_still_needed() {
        // An exception that no longer matches a real overlap is dead weight: remove it.
        let k = Keymap::with_defaults();
        for (chord, cmds, why) in EXCEPTIONS {
            assert!(!why.is_empty());
            let seq = Keystroke::parse_sequence(chord).unwrap();
            let found = k.bindings().iter().filter(|b| b.keys == seq && cmds.contains(&b.command.as_str())).count();
            assert!(found >= 2, "stale keymap exception for {chord}");
        }
    }

    #[test]
    fn terminal_focus_keeps_core_chords_away_from_the_shell_binding_set() {
        let k = Keymap::with_defaults();
        let mut ctx = ContextKeys::new();
        ctx.set("terminalFocus", true);
        ctx.set("panelFocus", true);
        ctx.set("notificationToastsVisible", true);
        ctx.set("hasSearchResult", true);
        let cmd = |s: &str| match k.resolve(&[], Keystroke::parse(s).unwrap(), &ctx) {
            Resolution::Command(c, _) => Some(c),
            _ => None,
        };
        // Escape, F4, alt+arrows and ctrl+t have no core binding under terminalFocus.
        for key in ["escape", "f4", "shift+f4", "alt+left", "alt+right"] {
            assert_eq!(cmd(key), None, "{key} must reach the shell");
        }
        // ctrl+t still resolves to a workbench command, but it is not on the skip-shell list.
        let t = cmd("ctrl+t").unwrap();
        assert!(!crate::terminal::DEFAULT_COMMANDS_TO_SKIP_SHELL.contains(&t.as_str()));
        // ctrl+- zooms out; ctrl+shift+- is history forward (no clash).
        assert_eq!(cmd("ctrl+-").as_deref(), Some("workbench.action.zoomOut"));
        assert_eq!(cmd("ctrl+shift+-").as_deref(), Some("workbench.action.navigateForward"));
        assert_eq!(cmd("ctrl+alt+-").as_deref(), Some("workbench.action.navigateBack"));
        // the key shown (tooltips, menus) is the platform's primary, as in VS Code
        let win = Keymap::with_defaults_for(true);
        assert_eq!(win.label_for("workbench.action.navigateBack").as_deref(), Some("Alt+LeftArrow"));
        assert_eq!(win.label_for("workbench.action.navigateForward").as_deref(), Some("Alt+RightArrow"));
        let linux = Keymap::with_defaults_for(false);
        assert_eq!(linux.label_for("workbench.action.navigateBack").as_deref(), Some("Ctrl+Alt+-"));
        assert_eq!(linux.label_for("workbench.action.navigateForward").as_deref(), Some("Ctrl+Shift+-"));
        // the other commands are unchanged
        assert_eq!(win.label_for("workbench.action.quickOpen"), linux.label_for("workbench.action.quickOpen"));
    }
}

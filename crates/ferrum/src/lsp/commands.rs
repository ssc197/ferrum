//! LSP commands (VS Code ids). Default keybindings live in `keymap/defaults.rs`.

#[allow(unused_imports)]
use ferrum_lsp::Requests as _;
use super::state::GotoKind;
use crate::commands::Command;
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use serde_json::Value;

fn c(id: &str, title: &str, f: impl Fn(&mut Workbench, &mut Cx, &Value) + 'static) -> Command {
    Command::new(id, title, f)
}

pub fn register(wb: &mut Workbench) {
    let r = &mut wb.commands;
    // Completion / snippets.
    r.register(c("editor.action.triggerSuggest", "Trigger Suggest", |wb, _, _| super::completion::trigger(wb)));
    r.register(c("hideSuggestWidget", "Hide Suggest Widget", |wb, _, _| super::completion::close_widget(wb)).hidden());
    r.register(c("acceptSelectedSuggestion", "Accept Selected Suggestion", |wb, cx, _| {
        let sel = wb.lsp.0.borrow().completion.as_ref().map(|c| c.selected);
        if let Some(i) = sel {
            super::completion::accept_index(wb, cx, i, false);
        }
    }).hidden());
    r.register(c("jumpToNextSnippetPlaceholder", "Go to Next Snippet Placeholder", |wb, _, _| super::snippet::next(wb)).hidden());
    r.register(c("jumpToPrevSnippetPlaceholder", "Go to Previous Snippet Placeholder", |wb, _, _| super::snippet::prev(wb)).hidden());
    r.register(c("leaveSnippet", "Leave Snippet", |wb, _, _| super::snippet::leave(wb)).hidden());
    // Hover / signature help.
    r.register(c("editor.action.showHover", "Show or Focus Hover", |wb, _, _| super::hover::show_at_caret(wb)).category("Editor"));
    r.register(c("editor.action.triggerParameterHints", "Trigger Parameter Hints", |wb, _, _| super::signature::trigger(wb)).category("Editor"));
    r.register(c("closeParameterHints", "Close Parameter Hints", |wb, _, _| super::signature::close(wb)).hidden());
    // Navigation.
    r.register(c("editor.action.revealDefinition", "Go to Definition", |wb, _, _| super::nav::goto(wb, GotoKind::Definition)));
    r.register(c("editor.action.goToTypeDefinition", "Go to Type Definition", |wb, _, _| super::nav::goto(wb, GotoKind::TypeDefinition)));
    r.register(c("editor.action.goToImplementation", "Go to Implementations", |wb, _, _| super::nav::goto(wb, GotoKind::Implementation)));
    r.register(c("editor.action.revealDeclaration", "Go to Declaration", |wb, _, _| super::nav::goto(wb, GotoKind::Declaration)));
    r.register(c("editor.action.goToReferences", "Go to References", |wb, _, _| super::nav::references(wb)));
    r.register(c("workbench.action.gotoSymbol", "Go to Symbol in Editor...", |wb, _, _| super::nav::document_symbols(wb)));
    r.register(c("workbench.action.showAllSymbols", "Go to Symbol in Workspace...", |wb, _, _| super::nav::workspace_symbols(wb)));
    // Problems.
    r.register(c("editor.action.marker.nextInFiles", "Go to Next Problem in Files (Error, Warning, Info)", |wb, cx, _| {
        super::diagnostics::goto_next(wb, cx, true)
    }));
    r.register(c("editor.action.marker.prevInFiles", "Go to Previous Problem in Files (Error, Warning, Info)", |wb, cx, _| {
        super::diagnostics::goto_next(wb, cx, false)
    }));
    // Edits.
    r.register(c("editor.action.rename", "Rename Symbol", |wb, _, _| super::edits::rename(wb)));
    r.register(c("editor.action.formatDocument", "Format Document", |wb, _, _| super::edits::format_document(wb, false)));
    r.register(c("editor.action.formatSelection", "Format Selection", |wb, _, _| super::edits::format_document(wb, true)));
    r.register(c("editor.action.quickFix", "Quick Fix...", |wb, _, _| super::edits::code_actions(wb, true, None, false)));
    r.register(c("editor.action.codeAction", "Code Action", |wb, _, a| {
        let only: Option<Vec<String>> = a.get("kind").and_then(Value::as_str).map(|k| vec![k.to_string()]);
        let o: Option<Vec<&str>> = only.as_ref().map(|v| v.iter().map(|s| s.as_str()).collect());
        let apply = a.get("apply").and_then(Value::as_str) == Some("first");
        super::edits::code_actions(wb, true, o.as_deref(), apply)
    }).hidden());
    r.register(c("editor.action.organizeImports", "Organize Imports", |wb, _, _| {
        super::edits::code_actions(wb, true, Some(&["source.organizeImports"]), true)
    }));
    r.register(c("ferrum.lsp.applyCodeAction", "Apply Code Action", |wb, cx, a| {
        if let Some(i) = a.get("index").and_then(Value::as_u64) {
            super::edits::apply_code_action(wb, cx, i as usize);
        }
    }).hidden());
    // Server management.
    r.register(c("ferrum.lsp.restartServer", "Restart", |wb, _, a| super::supervision::restart_command(wb, a)).category("Language Server"));
    r.register(c("ferrum.lsp.showResourceUsage", "Show Resource Usage", |wb, _, _| super::supervision::usage_command(wb)).category("Language Server"));
    r.register(c("ferrum.lsp.configureLimit", "Configure Memory Limit", |wb, cx, _| super::supervision::configure_limit(wb, cx)).category("Language Server").hidden());
    r.register(c("ferrum.lsp.showLog", "Show Language Server Log", |wb, cx, _| show_log(wb, cx)).category("Developer"));
    r.register(c("ferrum.lsp.manageServers", "Language Servers...", |wb, _, _| crate::components::language_servers::manage(wb)).category("Extensions"));
    r.register(c("ferrum.lsp.statusMenu", "Language Server Status", |wb, _, _| super::supervision::status_menu(wb)).hidden());
    // gopls is built by the user's Go, in a terminal tab, on the user's choice only.
    r.register(c("ferrum.lsp.gopls.install", super::gopls::LABEL, |wb, cx, _| super::gopls::install(wb, cx)).category("Language Server").hidden());
    r.register(c("ferrum.lsp.gopls.cancel", "Cancel Building gopls", |wb, cx, _| super::gopls::cancel(wb, cx)).category("Language Server").hidden());
    r.register(c("ferrum.lsp.gopls.notNow", "Not Now", |wb, _, _| super::gopls::not_now(wb)).hidden());
    r.register(c("ferrum.lsp.gopls.dontAsk", "Don't Ask Again", |wb, _, _| super::gopls::dont_ask(wb)).hidden());
}

pub fn show_log(wb: &mut Workbench, cx: &mut Cx) {
    if let Some(i) = wb.panel.index_of(crate::output::ID) {
        wb.panel.active = i;
        wb.focus_panel(cx);
    }
}

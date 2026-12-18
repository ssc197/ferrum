//! gopls, the Go language server, is no component: the Go project publishes no program of it.
//! It is built by the user's own Go, `go install golang.org/x/tools/gopls@<version>` with the
//! version this build of Ferrum names (`ferrum_components::lsp::GOPLS_VERSION`).
//!
//! **Finding it.** The program check looks on `PATH` and then where Go installs programs
//! (`ferrum_lsp::gotool`: `GOBIN`, else `bin` of the first `GOPATH`, else `~/go/bin`), which is
//! often not on `PATH`. Either is the user's own program.
//!
//! **Offering it.** When gopls is found in neither place and `go` is on `PATH`, the missing
//! server is answered with a prompt ([`missing`]), the status menu and the "Language Servers..."
//! list offer [`LABEL`], and choosing it runs that one command in a terminal tab of its own
//! ([`install`]): in front of the user, with Go's output, ended by closing the tab. Nothing is
//! built before the user chooses it, and nothing in a folder that is not trusted. When the
//! command has ended well the Go documents that waited get their server. Without `go` the plain
//! notification says to install Go. Ferrum never removes gopls: it is the user's.
//!
//! **A WSL, SSH or container window.** All of it is about the host: its Ferrum server says
//! where its `go` and its gopls are (asked over the language server store channel), and the
//! command runs in a terminal of the host.

use super::backend::ServerKey;
use super::state::SrvStatus;
use crate::notify::{Level, ToastAction};
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use ferrum_components::lsp::{GOPLS_PACKAGE, GOPLS_VERSION, gopls_install_args};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub const COMMAND: &str = "gopls";
/// What the prompt, the status menu and the list call the install.
pub const LABEL: &str = "Install gopls with Go";
/// The tag of the terminal task that runs the install.
pub const TAG: &str = "lsp.install.gopls";
/// The `dont_show` key of "Don't Ask Again", which is also the prompt's key.
pub const KEY: &str = "components.lsp.gopls";

/// What this window knows and did about gopls (session only).
#[derive(Default)]
pub struct State {
    /// The install runs in its terminal tab.
    running: bool,
    /// The prompt was shown, or answered, in this session.
    asked: bool,
    /// How many prompts were shown and how many installs were started (`/lsp/gopls`).
    shown: u32,
    started: u32,
    /// The command line of the last install that was started.
    last: Option<(String, Vec<String>)>,
    /// The connected host's `go` and gopls, with the connection they were said on.
    host: Option<(u64, Option<String>, Option<String>)>,
    /// The question to the host whose answer decides the prompt, with the language's name.
    asking: Option<(u64, String)>,
}

/// The line the install runs, as it is shown.
pub fn command_text() -> String {
    format!("go install {GOPLS_PACKAGE}@{GOPLS_VERSION}")
}

/// `go` on this computer's `PATH`, resolved like every program Ferrum starts (no relative
/// entry), and never one that lies in a folder that is not trusted.
fn local_go() -> Option<PathBuf> {
    let go = ferrum_lsp::resolve_program("go", std::env::var_os("PATH").as_deref(), &ferrum_platform::cli::neutral_dir()).ok()?;
    let real = ferrum_platform::paths::canonicalize(&go).ok()?;
    let untrusted = |p: &Path| crate::trust::decide(p.parent().unwrap_or(p)) == crate::trust::Decision::Untrusted;
    (!untrusted(&go) && !untrusted(&real)).then_some(go)
}

/// The `go` the install would run: this computer's, or the connected host's as its Ferrum
/// server said it on this connection.
pub fn go(wb: &Workbench) -> Option<String> {
    if !wb.host.is_remote() {
        return local_go().map(|p| p.display().to_string());
    }
    let generation = wb.host.generation();
    wb.components.gopls.host.as_ref().filter(|(g, _, _)| *g == generation).and_then(|(_, go, _)| go.clone())
}

/// May gopls be built from this window: never for a folder that is not trusted.
fn folder_allows(wb: &Workbench) -> bool {
    match &wb.workspace {
        None => !wb.host.is_remote(),
        Some(_) => super::config::trusted_folder(wb).is_some(),
    }
}

/// The servers that wait for gopls: not found under that command, in a place that may start one.
fn waiting(wb: &Workbench) -> Vec<ServerKey> {
    let rc = super::rc(wb);
    let keys: Vec<ServerKey> = rc.borrow().servers.iter().filter(|(_, v)| v.status == SrvStatus::NotInstalled && v.command == COMMAND).map(|(k, _)| k.clone()).collect();
    keys.into_iter().filter(|k| super::supervision::start_refused(wb, k).is_none()).collect()
}

/// Is the install offered now: a trusted folder, `go` known, and not already running?
pub fn offered(wb: &Workbench) -> bool {
    folder_allows(wb) && !wb.components.gopls.running && go(wb).is_some()
}

fn dont_show(wb: &Workbench) -> bool {
    wb.store.state.dont_show.iter().any(|k| k == KEY)
}

fn prompt(wb: &mut Workbench, language: &str) {
    if wb.components.gopls.asked || dont_show(wb) || wb.components.gopls.running {
        wb.components.gopls.asked = true;
        return;
    }
    wb.components.gopls.asked = true;
    wb.components.gopls.shown += 1;
    let place = if wb.host.is_remote() { format!(" in {}", wb.host.label()) } else { String::new() };
    let text = format!("{language} language support (gopls) is not installed{place}. Your Go can build it: {}.", command_text());
    let actions = vec![
        ToastAction::new(LABEL, "ferrum.lsp.gopls.install", Value::Null),
        ToastAction::new("Not Now", "ferrum.lsp.gopls.notNow", Value::Null),
        ToastAction::new("Don't Ask Again", "ferrum.lsp.gopls.dontAsk", Value::Null),
    ];
    wb.toasts.push_keyed(KEY, Level::Info, &text, actions, true);
}

/// gopls was not found for `key` (`language`: the language's name). True: the install is offered
/// (or the host is being asked whether it can be), and that stands in for the plain
/// notification. False: there is nothing to offer here (no `go`, or a place that may not start
/// a server), and the caller says what it always said.
pub fn missing(wb: &mut Workbench, key: &ServerKey, language: &str) -> bool {
    if super::supervision::start_refused(wb, key).is_some() || !folder_allows(wb) {
        return false;
    }
    if !wb.host.is_remote() {
        if !key.root.as_local().is_some_and(crate::trust::code_allowed) || local_go().is_none() {
            return false;
        }
        prompt(wb, language);
        return true;
    }
    // On a host: what its Ferrum server says. Known from this connection: decided now.
    let generation = wb.host.generation();
    if let Some((_, go, _)) = wb.components.gopls.host.as_ref().filter(|(g, _, _)| *g == generation) {
        if go.is_none() {
            return false;
        }
        prompt(wb, language);
        return true;
    }
    if wb.components.gopls.asking.is_some() {
        return true;
    }
    match crate::components::language_servers::ask_host(wb) {
        Some(request) => {
            wb.components.gopls.asking = Some((request, language.to_string()));
            true
        }
        // A host whose Ferrum server does not answer such questions: the plain notification.
        None => false,
    }
}

/// The host answered a question of the store channel: where its `go` and its gopls are. When it
/// is the answer that a missing gopls waited for, the prompt is shown, or the user is told to
/// install Go there.
pub fn host_answered(wb: &mut Workbench, request: u64, go: Option<String>, gopls: Option<String>) {
    let has_go = go.is_some();
    wb.components.gopls.host = Some((wb.host.generation(), go, gopls));
    let Some((_, language)) = wb.components.gopls.asking.take_if(|(id, _)| *id == request) else { return };
    if has_go && folder_allows(wb) {
        prompt(wb, &language);
    } else {
        let how = super::nav::install_hint("go", Some(&wb.host.label())).unwrap_or_default();
        wb.notify(Level::Info, &format!("No language server for {language}: `gopls` was not found. {how}, or set \"ferrum.lsp.servers\"."));
    }
}

/// The connected host's gopls, as its Ferrum server said it on this connection.
pub fn host_program(wb: &Workbench) -> Option<String> {
    let generation = wb.host.generation();
    wb.components.gopls.host.as_ref().filter(|(g, _, _)| *g == generation).and_then(|(_, _, gopls)| gopls.clone())
}

/// Does a missing gopls wait for the host's answer?
pub fn asking(wb: &Workbench) -> bool {
    wb.components.gopls.asking.is_some()
}

/// The window left its host, or the connection is gone: nothing that was known or asked there
/// holds any more.
pub fn host_gone(wb: &mut Workbench) {
    let g = &mut wb.components.gopls;
    g.host = None;
    g.asking = None;
    g.asked = false;
    wb.toasts.dismiss_key(KEY);
}

/// Run `go install golang.org/x/tools/gopls@<version>` in a terminal tab of its own. Only on
/// the user's choice, only with a trusted folder, and one at a time.
pub fn install(wb: &mut Workbench, cx: &mut Cx) {
    wb.toasts.dismiss_key(KEY);
    if wb.components.gopls.running {
        return wb.notify(Level::Info, "gopls is being built in the terminal.");
    }
    if !folder_allows(wb) {
        return wb.notify(Level::Warning, "gopls is not built from a folder that is not trusted. Trust the folder first.");
    }
    let Some(program) = go(wb) else {
        let remote = wb.host.is_remote().then(|| wb.host.label());
        let how = super::nav::install_hint("go", remote.as_deref()).unwrap_or_default();
        return wb.notify(Level::Info, &format!("Go was not found. {how}."));
    };
    // On a host the command runs there, in the directory of its `go`: `go install` of a
    // package at a version reads no project of the working directory.
    let remote_cwd = if wb.host.is_remote() {
        match Path::new(&program).parent().and_then(crate::agent::remote::to_remote) {
            Some(dir) => Some(dir),
            None => return wb.notify(Level::Error, &format!("gopls could not be built in {}: the place of its Go is not known.", wb.host.label())),
        }
    } else {
        None
    };
    let args = gopls_install_args();
    let task = crate::terminal::Task { program: program.clone(), args: args.clone(), cwd: ferrum_platform::cli::neutral_dir(), title: "Install gopls".into(), tag: TAG.into(), remote_cwd };
    if crate::terminal::run_task(wb, cx, task) {
        let g = &mut wb.components.gopls;
        g.running = true;
        g.started += 1;
        g.last = Some((program, args));
        wb.notify(Level::Info, &format!("Building gopls in the terminal: {}. Close its tab to cancel.", command_text()));
    } else {
        wb.notify(Level::Error, &format!("The terminal could not be opened. Run `{}` in a terminal of your own.", command_text()));
    }
}

/// End the install: its terminal tab is closed and the command with it.
pub fn cancel(wb: &mut Workbench, cx: &mut Cx) {
    if wb.components.gopls.running {
        crate::terminal::close_task(wb, cx, TAG);
    }
}

/// A terminal task ended. True when it was the install: with exit code 0 the servers that
/// waited for gopls are started (the program check finds it where Go put it), otherwise the
/// user is told; its output stays in the terminal.
pub fn task_exited(wb: &mut Workbench, tag: &str, code: Option<i32>) -> bool {
    if tag != TAG {
        return false;
    }
    wb.components.gopls.running = false;
    match code {
        Some(0) => {
            wb.toasts.dismiss_key(KEY);
            super::supervision::start_installed(wb, COMMAND);
        }
        Some(n) => wb.notify(Level::Warning, &format!("Go could not build gopls (exit code {n}). What it said is in the terminal.")),
        None => wb.notify(Level::Info, "Building gopls was cancelled."),
    }
    true
}

/// The prompt's "Not Now": nothing more this session.
pub fn not_now(wb: &mut Workbench) {
    wb.toasts.dismiss_key(KEY);
}

/// The prompt's "Don't Ask Again", remembered in the state store.
pub fn dont_ask(wb: &mut Workbench) {
    wb.toasts.dismiss_key(KEY);
    if !dont_show(wb) {
        wb.store.state.dont_show.push(KEY.to_string());
        wb.store.save_in_background();
    }
}

/// What the status menu offers for a gopls that was not found: [`LABEL`] while it can be built
/// from here, "Cancel building gopls" while it is.
pub fn menu_item(wb: &Workbench) -> Option<(&'static str, &'static str)> {
    if wb.components.gopls.running {
        return Some(("Cancel building gopls", "ferrum.lsp.gopls.cancel"));
    }
    (offered(wb) && !waiting(wb).is_empty()).then_some((LABEL, "ferrum.lsp.gopls.install"))
}

/// Where gopls is on this computer: on `PATH`, or where Go installs programs.
pub fn local_program() -> Option<PathBuf> {
    ferrum_lsp::resolve_program(COMMAND, std::env::var_os("PATH").as_deref(), &ferrum_platform::cli::neutral_dir()).ok().or_else(|| ferrum_lsp::gotool::find(COMMAND, &|_| None))
}

/// The row of "Language Servers..." for gopls: its state (`found`: where it is, when it is
/// there), and whether choosing the row starts the install.
pub fn row(wb: &Workbench, found: Option<&str>) -> (String, bool) {
    if let Some(path) = found {
        return (format!("Installed with Go ({})", crate::pathfmt::escape(path)), false);
    }
    if wb.components.gopls.running {
        return ("Being built in the terminal".into(), false);
    }
    if go(wb).is_none() {
        return ("Not installed (needs Go)".into(), false);
    }
    if !folder_allows(wb) {
        return ("Not installed (the folder is not trusted)".into(), false);
    }
    (format!("Not installed ({LABEL}: {})", command_text()), true)
}

/// `/lsp/gopls`: what this window did about gopls.
pub fn dump(wb: &Workbench) -> Value {
    let g = &wb.components.gopls;
    json!({
        "running": g.running,
        "prompts": g.shown,
        "installs": g.started,
        "last": g.last.as_ref().map(|(program, args)| json!({ "program": program, "args": args })),
        "go": go(wb),
        "offered": offered(wb),
        "asking": g.asking.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_names_the_pinned_version() {
        assert_eq!(command_text(), "go install golang.org/x/tools/gopls@v0.25.0");
        assert_eq!(gopls_install_args(), ["install", "golang.org/x/tools/gopls@v0.25.0"]);
    }
}

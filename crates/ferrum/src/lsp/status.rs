//! Status bar items: problem counts (left) and the language server state (right).

#[allow(unused_imports)]
use ferrum_lsp::Requests as _;
use super::state::SrvStatus;
use crate::statusbar::StatusItem;
use crate::workbench::Workbench;

pub fn update(wb: &mut Workbench) {
    let rc = super::rc(wb);
    let s = rc.borrow();
    if !s.installed {
        return;
    }
    if !wb.is_trusted() {
        drop(s);
        wb.status.remove("lsp.problems.errors");
        wb.status.remove("lsp.problems.warnings");
        wb.status.set(
            StatusItem::new("lsp.status", "Restricted Mode: language servers disabled")
                .right(55)
                .command("workbench.trust.manage")
                .tooltip("This folder is not trusted, so no language server is started. Click to manage workspace trust."),
        );
        return;
    }
    let (e, w, _) = s.counts();
    let active = wb.active_doc_id();
    // The active file has no server because its location is not trusted.
    if let Some(bad) = active.and_then(|id| s.restricted_inside.get(&id)).cloned() {
        drop(s);
        wb.status.set(
            StatusItem::new("lsp.status", "Restricted: folder contains an untrusted folder")
                .right(55)
                .command("workbench.trust.manageFolders")
                .tooltip(&format!(
                    "No language server runs here: its root contains '{}', which you marked as not trusted (a server would read it). \
                     Open a folder that does not contain it, or remove that decision in Manage Trusted Folders.",
                    crate::pathfmt::path(&bad)
                )),
        );
        wb.status.remove("lsp.problems.errors");
        wb.status.remove("lsp.problems.warnings");
        return;
    }
    if let Some(dir) = active.and_then(|id| s.restricted.get(&id)).cloned() {
        drop(s);
        wb.status.set(
            StatusItem::new("lsp.status", "Restricted: no language server for this file")
                .right(55)
                .command("workbench.trust.trustFileFolder")
                .tooltip(&format!(
                    "'{}' is not a trusted folder, so no language server runs for this file. Click to trust the folder.",
                    dir.display()
                )),
        );
        wb.status.remove("lsp.problems.errors");
        wb.status.remove("lsp.problems.warnings");
        return;
    }
    let server = active.and_then(|id| s.docs.get(&id)).map(|t| t.server.clone()).or_else(|| {
        // A document whose server is missing / failed still shows its state.
        let lang = active.and_then(|id| wb.docs.get(id)).map(|d| d.language.id)?;
        s.servers.keys().find(|k| k.language_id == lang).cloned()
    });
    let status = server.as_ref().and_then(|k| s.servers.get(k).map(|v| (k, v)));
    let status_item = status.map(|(k, v)| {
        let name = if !v.name.is_empty() {
            v.name.clone()
        } else if !v.command.is_empty() {
            v.command.clone()
        } else {
            k.language_id.clone()
        };
        let progress = v.progress.values().next().map(|p| {
            let mut t = p.title.clone();
            if let Some(m) = &p.message
                && !m.is_empty()
            {
                t = format!("{t} {m}");
            }
            if let Some(pc) = p.percentage {
                t = format!("{t} {pc}%");
            }
            t
        });
        let badge = {
            let mut b = String::new();
            if let Some(w) = v.warned {
                b.push_str(&format!(" \u{26a0} {}", super::supervision::fmt_bytes(w)));
            }
            if let Some(p) = v.cpu_hint {
                b.push_str(&format!(" \u{26a0} CPU {p}%"));
            }
            b
        };
        let (text, tip) = match v.status {
            SrvStatus::Starting => (format!("{name}: starting"), "Language server is starting"),
            SrvStatus::Ready => match &progress {
                Some(p) => (format!("{name}: {p}{badge}"), "Language server is working"),
                None => (format!("{name}{badge}"), if v.warned.is_some() { "Language server is using a lot of memory" } else { "Language server is ready" }),
            },
            SrvStatus::Restarting => (format!("{name}: restarting"), "Language server crashed and is restarting"),
            SrvStatus::RestartingMemory => (format!("{name}: restarting (memory)"), "Language server exceeded its memory limit and is restarting"),
            SrvStatus::StoppedMemory => (
                format!("{name}: stopped (memory)"),
                "Language server was stopped after repeatedly exceeding its memory limit. Use Restart Server to start it again",
            ),
            SrvStatus::StoppedIdle => (format!("{name}: not running"), "Language server shut down while idle; it starts again when a file is opened"),
            SrvStatus::NotInstalled => (format!("{name}: not installed"), "Language server executable not found"),
            SrvStatus::Failed => (format!("{name}: stopped"), "Language server crashed repeatedly"),
            SrvStatus::Stopped => (format!("{name}: stopped"), "Language server stopped"),
            SrvStatus::Refused => (format!("{name}: refused"), "The language server command was refused (see the Output panel)"),
        };
        let tip = match server.as_ref() {
            Some(k) => super::supervision::tooltip(&s, k, tip),
            None => tip.to_string(),
        };
        (text, tip)
    });
    drop(s);
    // "0 problems" when clean, else "2 errors, 1 warning" with a Clay /
    // Brass dot before each count (same ids and command).
    let plural = |n: usize, one: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") };
    let errors = match (e, w) {
        (0, 0) => Some(StatusItem::new("lsp.problems.errors", "0 problems")),
        (0, _) => None,
        (e, w) => Some(StatusItem::new("lsp.problems.errors", format!("{}{}", plural(e, "error"), if w > 0 { "," } else { "" })).dot(wb.theme.state_danger)),
    };
    match errors {
        Some(it) => wb.status.set(it.left(90).command("workbench.actions.view.problems").tooltip("Errors")),
        None => wb.status.remove("lsp.problems.errors"),
    }
    if w > 0 {
        wb.status.set(
            StatusItem::new("lsp.problems.warnings", plural(w, "warning"))
                .left(89)
                .dot(wb.theme.state_warning)
                .command("workbench.actions.view.problems")
                .tooltip("Warnings"),
        );
    } else {
        wb.status.remove("lsp.problems.warnings");
    }
    match status_item {
        Some((text, tip)) => {
            let tip = with_workspace_keys(&super::rc(wb).borrow().settings_json, &tip);
            wb.status.set(StatusItem::new("lsp.status", text).right(55).command("ferrum.lsp.statusMenu").tooltip(&tip))
        }
        None => wb.status.remove("lsp.status"),
    }
}

/// The tooltip plus the workspace-layer settings the servers are answered (shown, since
/// a trusted folder's settings may still point a server at code elsewhere).
fn with_workspace_keys(t: &super::config::ConfigTable, tip: &str) -> String {
    if t.workspace_keys.is_empty() {
        return tip.to_string();
    }
    const MAX: usize = 8;
    let mut keys: Vec<String> = t.workspace_keys.iter().take(MAX).map(|k| crate::pathfmt::escape(k)).collect();
    if t.workspace_keys.len() > MAX {
        keys.push(format!("… and {} more", t.workspace_keys.len() - MAX));
    }
    let mut out = format!("{tip}\nWorkspace settings sent to the server: {}", keys.join(", "));
    if !t.outside_paths.is_empty() {
        out.push_str(&format!(
            "\nPoint outside the folder: {}",
            t.outside_paths.iter().map(|k| crate::pathfmt::escape(k)).collect::<Vec<_>>().join(", ")
        ));
    }
    out
}

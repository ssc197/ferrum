//! "Always allow": which of Claude Code's `permission_suggestions` Ferrum offers, rebuilt
//! from exactly what the label shows.
//!
//! Decision table:
//!
//! | suggestion | offered when | echoed as |
//! |---|---|---|
//! | `addRules` allow, non-execute tool (Edit, Write, Read, WebFetch, `mcp__…`, …) | every rule well formed (tool name, optional specifier, within the length limits) | the rules shown, nothing else |
//! | `addRules` allow, execute tool (Bash, …) | the rule has an exact command or an explicit prefix (`npm test`, `npm run:*`); a tool-wide rule is dropped | the rules shown |
//! | `addRules` deny / ask, `replaceRules`, `removeRules`, `removeDirectories`, unknown | never | – |
//! | `setMode` `acceptEdits` / `plan` / `default` | the request is not execute-kind | `setMode` to that mode |
//! | `setMode` `bypassPermissions` / `dontAsk` / `auto` / unknown | never | – |
//! | `addDirectories` | the request is not execute-kind and every directory is inside the session's workspace roots | the (normalised) directories |
//!
//! Destination: `session` stays; `cliArg`, `userSettings`, `projectSettings`,
//! `localSettings` become `session` unless the user setting
//! `ferrum.agent.claude.allowPersistentRules` is on (then the CLI's destination is kept
//! and the label names the file it is saved to; project / local only with project
//! settings on). For an execute-kind request only execute rules are offered. Count and
//! length limits that would cut the label: no "Always" option at all.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::launch::Mode;
use super::tools::{known_non_executing, plain_tool_name};
use crate::bridge::paths;

/// Most items (rules + directories + modes) one "Always" option may remember.
pub const MAX_ITEMS: usize = 8;
pub const MAX_RULE: usize = 200;
pub const MAX_TOOL_NAME: usize = 100;
pub const MAX_DIR: usize = 300;
pub const MAX_LABEL: usize = 1500;

pub struct RememberCtx<'a> {
    /// The tool the request is for (exact name): an executing one unless it is one of
    /// [`known_non_executing`].
    pub request_tool: &'a str,
    pub cwd: &'a Path,
    /// The session's workspace roots (cwd + additional directories).
    pub roots: &'a [PathBuf],
    /// Project settings are loaded (`ferrum.agent.claude.projectSettings`).
    pub project_settings: bool,
    /// `ferrum.agent.claude.allowPersistentRules`.
    pub allow_persistent: bool,
    /// How directories are resolved on the session's host (`None`: this machine).
    pub view: Option<&'a dyn paths::FileView>,
}

pub struct Remembered {
    /// Exactly what the label shows, in the CLI's shape.
    pub echo: Vec<Value>,
    /// Rules for the file-editing tools: KEPT BY THE BRIDGE for this session, never handed
    /// to the CLI (tool, path pattern): a later edit they cover is allowed by the bridge,
    /// except an edit of a control file ([`crate::policy::always_excluded`]), outside the
    /// session's folders, or whose real location cannot be told — those still ask.
    pub held: Vec<(String, Option<String>)>,
    pub label: String,
    /// The mode an allowed `setMode` switches to.
    pub mode: Option<Mode>,
}

fn clean(s: &str, max: usize) -> Option<&str> {
    (!s.is_empty() && s.len() <= max && !s.chars().any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))).then_some(s)
}

/// An exact command or an explicit prefix (`cmd:*`, `cmd *`): no other wildcard.
fn specific(rule: &str) -> bool {
    let body = rule.strip_suffix(":*").or_else(|| rule.strip_suffix(" *")).unwrap_or(rule);
    !body.trim().is_empty() && !body.contains('*')
}

fn where_label(dest: &str, cwd: &Path) -> String {
    match dest {
        "userSettings" => "in all your projects (saved to ~/.claude/settings.json)".into(),
        "projectSettings" => format!("in this project (saved to {}, shared with the repository)", paths::normalize(cwd, ".claude/settings.json").path.display()),
        "localSettings" => format!("in this project (saved to {})", paths::normalize(cwd, ".claude/settings.local.json").path.display()),
        _ => "for this session".into(),
    }
}

/// The tools that edit files: their "Always" rules are kept by the bridge.
pub const EDIT_TOOLS: &[&str] = &["Edit", "MultiEdit", "Write", "NotebookEdit"];

/// A case variant of a known non-executing tool (`read`): not that tool.
fn known_non_executing_ci(tool: &str) -> bool {
    ["Read", "LS", "Glob", "Grep", "Edit", "MultiEdit", "Write", "NotebookEdit", "WebFetch", "WebSearch"].iter().any(|k| k.eq_ignore_ascii_case(tool))
}

/// A case variant of a known executing tool (`bash`, `BASH`): never.
fn is_variant_of_executing(tool: &str) -> bool {
    ["Bash", "BashOutput", "KillShell", "KillBash", "PowerShell", "Monitor", "REPL", "Workflow", "Skill", "TaskOutput", "SlashCommand"].iter().any(|k| k.eq_ignore_ascii_case(tool) && *k != tool)
}

/// The "Always allow" option for `suggestions`, or `None` (not offered).
pub fn remembered(suggestions: Option<&Value>, ctx: &RememberCtx<'_>) -> Option<Remembered> {
    let list = suggestions.and_then(Value::as_array)?;
    if list.len() > MAX_ITEMS {
        return None;
    }
    let exec_request = !known_non_executing(ctx.request_tool);
    // the session's roots as they really are (links resolved): a directory is inside only
    // if its real path is
    let default_view = paths::RootsFileView;
    let view: &dyn paths::FileView = ctx.view.unwrap_or(&default_view);
    let rules = view.rules();
    let real_roots: Vec<PathBuf> = ctx.roots.iter().map(|r| view.real_dir(r).unwrap_or_else(|| r.clone())).collect();
    let mut echo: Vec<Value> = Vec::new();
    // (what, where) per kept suggestion
    let mut parts: Vec<(String, String)> = Vec::new();
    let mut items = 0usize;
    let mut mode = None;
    let mut held: Vec<(String, Option<String>)> = Vec::new();
    let mut held_shown: Vec<String> = Vec::new();
    let mut network = false;
    for sug in list {
        let dest = match sug.get("destination").and_then(Value::as_str).unwrap_or("session") {
            "session" | "cliArg" => "session",
            d @ ("userSettings" | "projectSettings" | "localSettings") => {
                let repo = d != "userSettings";
                if ctx.allow_persistent && (!repo || ctx.project_settings) { d } else { "session" }
            }
            _ => continue,
        };
        match sug.get("type").and_then(Value::as_str) {
            Some("addRules") if sug.get("behavior").and_then(Value::as_str) == Some("allow") => {
                let rules = sug.get("rules").and_then(Value::as_array)?;
                if rules.len() > MAX_ITEMS {
                    return None;
                }
                let mut kept: Vec<Value> = Vec::new();
                let mut shown: Vec<String> = Vec::new();
                for r in rules {
                    // malformed or too long to show in full: no option at all
                    let tool = clean(r.get("toolName").and_then(Value::as_str)?, MAX_TOOL_NAME)?;
                    // exact names only: a variant (`bash`, `Bash `, `Bash(*)`) is never
                    // offered (no option at all: the label could not say what it allows)
                    if !plain_tool_name(tool) || (!known_non_executing(tool) && known_non_executing_ci(tool)) || is_variant_of_executing(tool) {
                        return None;
                    }
                    let content = match r.get("ruleContent") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(c)) => Some(clean(c, MAX_RULE)?),
                        Some(_) => return None,
                    };
                    let exec_tool = !known_non_executing(tool);
                    if exec_tool && !content.is_some_and(specific) {
                        continue; // a tool-wide or wildcard rule for running commands: never
                    }
                    if exec_request && !exec_tool {
                        continue;
                    }
                    let text = match content {
                        Some(c) => format!("{tool}({c})"),
                        None => format!("every {tool} call"),
                    };
                    if EDIT_TOOLS.contains(&tool) {
                        // kept by the bridge, for this session only (whatever the destination)
                        held.push((tool.to_string(), content.map(str::to_string)));
                        held_shown.push(text);
                        items += 1;
                        continue;
                    }
                    network |= matches!(tool, "WebFetch" | "WebSearch");
                    let mut v = json!({ "toolName": tool });
                    if let Some(c) = content {
                        v["ruleContent"] = json!(c);
                    }
                    shown.push(text);
                    kept.push(v);
                }
                if kept.is_empty() {
                    continue;
                }
                items += kept.len();
                echo.push(json!({ "type": "addRules", "behavior": "allow", "destination": dest, "rules": kept }));
                parts.push((shown.join(", "), where_label(dest, ctx.cwd)));
            }
            Some("setMode") if !exec_request => {
                let m = match sug.get("mode").and_then(Value::as_str) {
                    Some("acceptEdits") => Mode::AutoEdit,
                    Some("plan") => Mode::Plan,
                    Some("default") => Mode::Ask,
                    _ => continue, // unattended or unknown: never
                };
                items += 1;
                mode = Some(m);
                echo.push(json!({ "type": "setMode", "mode": m.id(), "destination": dest }));
                let what = match m {
                    Mode::AutoEdit => "edits of any file without asking, control files included (switches to Auto-edit)".to_string(),
                    m => format!("switching to {}", m.name()),
                };
                parts.push((what, where_label(dest, ctx.cwd)));
            }
            Some("addDirectories") if !exec_request => {
                let dirs = sug.get("directories").and_then(Value::as_array)?;
                if dirs.len() > MAX_ITEMS {
                    return None;
                }
                let mut kept: Vec<String> = Vec::new();
                let mut inside = true;
                for d in dirs {
                    let d = clean(d.as_str()?, MAX_DIR)?;
                    let n = paths::normalize(ctx.cwd, d);
                    // the real directory (links resolved): checked and shown and echoed
                    // as such; one that does not exist is not offered
                    let real = view.real_dir(&n.path);
                    match real {
                        Some(r) if n.ok && real_roots.iter().any(|root| rules.is_within(&r, root)) => kept.push(r.to_string_lossy().into_owned()),
                        _ => inside = false,
                    }
                }
                if !inside || kept.is_empty() {
                    continue; // outside the workspace: never
                }
                items += kept.len();
                parts.push((format!("access to {}", kept.join(", ")), where_label(dest, ctx.cwd)));
                echo.push(json!({ "type": "addDirectories", "directories": kept, "destination": dest }));
            }
            _ => continue,
        }
        if items > MAX_ITEMS {
            return None;
        }
    }
    if !held_shown.is_empty() {
        parts.push((format!("{} except control files (.git/, .envrc, .vscode/, agent configuration such as .claude/ and CLAUDE.md, CI and hook files), which still ask", held_shown.join(", ")), "for this session (kept by Ferrum)".into()));
    }
    if echo.is_empty() && held.is_empty() {
        return None;
    }
    // "Always allow A for this session; B in all your projects (saved to …)"
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for (what, wh) in parts {
        match groups.iter_mut().find(|g| g.0 == wh) {
            Some(g) => g.1.push(what),
            None => groups.push((wh, vec![what])),
        }
    }
    let mut label = format!("Always allow {}", groups.iter().map(|(wh, w)| format!("{} {wh}", w.join("; "))).collect::<Vec<_>>().join("; and "));
    if network {
        label.push_str(". Network: the agent then fetches from the internet without asking");
    }
    if label.chars().count() > MAX_LABEL {
        return None;
    }
    Some(Remembered { echo, held, label, mode })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx<'a>(kind: &'static str, roots: &'a [PathBuf], persistent: bool) -> RememberCtx<'a> {
        let request_tool = match kind {
            "execute" => "Bash",
            "edit" => "Edit",
            other => other,
        };
        RememberCtx { request_tool, cwd: Path::new("/w"), roots, project_settings: false, allow_persistent: persistent, view: None }
    }

    #[test]
    fn the_always_allow_decision_table() {
        let roots = [PathBuf::from("/w")];
        let r = |kind, s: Value, p| remembered(Some(&s), &ctx(kind, &roots, p));
        // execute: exact and prefix rules only, label shows the rule text
        let x = r("execute", json!([{"type":"addRules","behavior":"allow","destination":"session","rules":[{"toolName":"Bash","ruleContent":"npm run test:*"},{"toolName":"Bash"},{"toolName":"Bash","ruleContent":"*"},{"toolName":"Bash","ruleContent":"rm * -rf"}]}]), false).unwrap();
        assert_eq!(x.echo, vec![json!({"type":"addRules","behavior":"allow","destination":"session","rules":[{"toolName":"Bash","ruleContent":"npm run test:*"}]})]);
        assert_eq!(x.label, "Always allow Bash(npm run test:*) for this session");
        assert!(r("execute", json!([{"type":"addRules","behavior":"allow","destination":"session","rules":[{"toolName":"Bash"}]}]), false).is_none());
        // execute: no mode or directory grants
        assert!(r("execute", json!([{"type":"setMode","mode":"acceptEdits","destination":"session"}]), false).is_none());
        // unattended modes never; Auto-edit for edits, session by default
        assert!(r("edit", json!([{"type":"setMode","mode":"bypassPermissions","destination":"session"}]), false).is_none());
        let m = r("edit", json!([{"type":"setMode","mode":"acceptEdits","destination":"userSettings"}]), false).unwrap();
        assert_eq!(m.echo, vec![json!({"type":"setMode","mode":"acceptEdits","destination":"session"})]);
        assert_eq!(m.mode, Some(Mode::AutoEdit));
        // persistent with the user setting: kept, the label names the file
        let p = r("edit", json!([{"type":"addRules","behavior":"allow","destination":"userSettings","rules":[{"toolName":"Read"}]}]), true).unwrap();
        assert_eq!(p.echo[0]["destination"], "userSettings");
        assert!(p.label.contains("saved to ~/.claude/settings.json"), "{}", p.label);
        // project destinations need project settings on, even with the user setting
        let q = r("edit", json!([{"type":"addRules","behavior":"allow","destination":"projectSettings","rules":[{"toolName":"Read"}]}]), true).unwrap();
        assert_eq!(q.echo[0]["destination"], "session");
        // cliArg -> session
        let c = r("edit", json!([{"type":"addRules","behavior":"allow","destination":"cliArg","rules":[{"toolName":"Read"}]}]), true).unwrap();
        assert_eq!(c.echo[0]["destination"], "session");
        // directories: inside the workspace only (real paths: see the test below)
        assert!(r("edit", json!([{"type":"addDirectories","directories":["/"],"destination":"session"}]), false).is_none());
        assert!(r("edit", json!([{"type":"addDirectories","directories":["sub/../lib"],"destination":"session"}]), false).is_none(), "a directory that does not exist is not offered");
        // removals and deny rules never
        assert!(r("edit", json!([{"type":"removeRules","behavior":"allow","destination":"session","rules":[{"toolName":"Edit"}]}]), false).is_none());
        assert!(r("edit", json!([{"type":"addRules","behavior":"deny","destination":"session","rules":[{"toolName":"Edit"}]}]), false).is_none());
        // cut labels: no option
        let many: Vec<Value> = (0..9).map(|i| json!({"toolName":"Edit","ruleContent":format!("f{i}")})).collect();
        assert!(r("edit", json!([{"type":"addRules","behavior":"allow","destination":"session","rules":many}]), false).is_none());
        assert!(r("edit", json!([{"type":"addRules","behavior":"allow","destination":"session","rules":[{"toolName":"Edit","ruleContent":"x".repeat(201)}]}]), false).is_none());
        assert!(r("edit", json!([{"type":"addRules","behavior":"allow","destination":"session","rules":[{"ruleContent":"no tool"}]}]), false).is_none());
        assert!(r("edit", json!([{"type":"addRules","behavior":"allow","destination":"session","rules":[{"toolName":"Edit","ruleContent":"a\u{202e}b"}]}]), false).is_none());
        // extra fields are never echoed
        let e = r("edit", json!([{"type":"addRules","behavior":"allow","destination":"session","x":1,"rules":[{"toolName":"Read","ruleContent":"a","y":2}]}]), false).unwrap();
        assert_eq!(e.echo, vec![json!({"type":"addRules","behavior":"allow","destination":"session","rules":[{"toolName":"Read","ruleContent":"a"}]})]);
    }

    /// Only KNOWN non-executing tools get a rule without a specifier; every other tool
    /// (code-running ones of the CLI, unknown and MCP tools) is executing; exact names only.
    #[test]
    fn tool_wide_rules_only_for_known_non_executing_tools() {
        let roots = [PathBuf::from("/w")];
        let rule = |tool: &str| json!([{"type":"addRules","behavior":"allow","destination":"session","rules":[{"toolName":tool}]}]);
        for tool in ["Monitor", "PowerShell", "bash", "Bash ", "Bash(*)", "mcp__srv__run_shell", "Skill", "SlashCommand", "REPL", "Workflow", "TaskOutput", "Unknown", "read"] {
            let c = RememberCtx { request_tool: tool, cwd: Path::new("/w"), roots: &roots, project_settings: false, allow_persistent: false, view: None };
            assert!(remembered(Some(&rule(tool)), &c).is_none(), "{tool}: no tool-wide grant");
        }
        // the request is for a code-running tool: no mode and no directory grant
        for tool in ["PowerShell", "Monitor", "mcp__srv__x", "Unknown"] {
            let c = RememberCtx { request_tool: tool, cwd: Path::new("/w"), roots: &roots, project_settings: false, allow_persistent: false, view: None };
            assert!(remembered(Some(&json!([{"type":"setMode","mode":"acceptEdits","destination":"session"},{"type":"addDirectories","directories":["/w"],"destination":"session"}])), &c).is_none(), "{tool}");
        }
        // a known read tool: tool-wide stays possible
        let c = RememberCtx { request_tool: "Read", cwd: Path::new("/w"), roots: &roots, project_settings: false, allow_persistent: false, view: None };
        assert_eq!(remembered(Some(&rule("Read")), &c).unwrap().label, "Always allow every Read call for this session");
        // an executing tool with an exact command is still offered
        let c = RememberCtx { request_tool: "PowerShell", cwd: Path::new("/w"), roots: &roots, project_settings: false, allow_persistent: false, view: None };
        let x = remembered(Some(&json!([{"type":"addRules","behavior":"allow","destination":"session","rules":[{"toolName":"PowerShell","ruleContent":"Get-ChildItem"}]}])), &c).unwrap();
        assert_eq!(x.label, "Always allow PowerShell(Get-ChildItem) for this session");
    }

    /// Directories are judged, shown and echoed by their REAL path.
    #[cfg(unix)]
    #[test]
    fn directories_through_a_link_are_judged_by_their_real_path() {
        let td = tempfile::tempdir().unwrap();
        let ws = std::fs::canonicalize(td.path()).unwrap().join("w");
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        std::os::unix::fs::symlink("/", ws.join("link")).unwrap();
        std::os::unix::fs::symlink(ws.join("sub"), ws.join("alias")).unwrap();
        let roots = [ws.clone()];
        let c = RememberCtx { request_tool: "Read", cwd: &ws, roots: &roots, project_settings: false, allow_persistent: false, view: None };
        let dirs = |d: &str| json!([{"type":"addDirectories","directories":[d],"destination":"session"}]);
        assert!(remembered(Some(&dirs(&format!("{}/link", ws.display()))), &c).is_none(), "a link to / is outside");
        let a = remembered(Some(&dirs("alias")), &c).unwrap();
        assert_eq!(a.echo[0]["directories"], json!([ws.join("sub").to_string_lossy()]), "the real path is echoed");
        assert!(a.label.contains(&*ws.join("sub").to_string_lossy()), "{}", a.label);
    }
}

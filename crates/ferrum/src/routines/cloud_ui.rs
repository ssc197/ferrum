//! Codex Cloud tasks (`codex cloud list / status / diff / apply / exec`, on the user's
//! click only: no polling), the read-only Claude Code (claude.ai) routines listing, and
//! routine runs of a WSL folder through the Ferrum server.
//!
//! Every command runs on a background thread with the program Ferrum's program policy
//! resolves (never one inside a folder), no shell, a deadline and bounded output. `list`,
//! `status` and `diff` and the Claude listing run in the user's home; `apply` and `exec`
//! run in the open folder (trusted, and only after the project-configuration gate passed).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ferrum_agent::routines::cloud::{self, ClaudeListing, CloudTask};
use ferrum_agent::routines::store::{FileContent, RunRecord, RunStatus, Trigger};
use ferrum_agent::routines::{AgentKind, Routine};
use ferrum_gfx::Cx;
use serde_json::{Value, json};

use super::{Msg, st};
use crate::commands::Command;
use crate::notify::Level;
use crate::workbench::Workbench;

#[derive(Default)]
pub struct CloudUi {
    pub tasks: Option<Result<Vec<CloudTask>, String>>,
    /// `codex cloud list --json` output Ferrum could not read (shown raw).
    pub raw: Option<String>,
    pub busy: Option<String>,
    pub status: BTreeMap<String, String>,
    pub diffs: BTreeMap<String, String>,
    pub claude: Option<ClaudeListing>,
    pub claude_busy: bool,
    pub claude_error: Option<String>,
    /// Commands run (tests, diagnostics).
    pub commands: Vec<String>,
    pub applied: Vec<String>,
    /// Codex Cloud was listed once automatically this session (the view opened while the
    /// section was enabled and never listed): never again on its own (no polling).
    pub auto_listed: bool,
    /// "Routines: Show Codex Cloud Tasks" asked for the list: its answer is reported.
    pub list_reported: bool,
    /// Persisted per user (`<config>/routines/cloud-state.json`): a task was created
    /// through Ferrum, and how many routines the last Claude Code refresh returned.
    pub codex_created: bool,
    pub claude_count: Option<usize>,
}

/// User-layer settings (restricted: a workspace cannot set them) that turn the sections on.
pub const CODEX_ENABLED_KEY: &str = "ferrum.routines.codexCloud.enabled";
pub const CLAUDE_ENABLED_KEY: &str = "ferrum.routines.claudeCloud.enabled";

fn user_bool(wb: &Workbench, key: &str) -> bool {
    ferrum_workspace::settings::lookup(wb.settings.user_layer(), key).and_then(|v| v.as_bool()).unwrap_or(false)
}

pub fn codex_enabled(wb: &Workbench) -> bool {
    user_bool(wb, CODEX_ENABLED_KEY)
}

pub fn claude_enabled(wb: &Workbench) -> bool {
    user_bool(wb, CLAUDE_ENABLED_KEY)
}

/// The CODEX CLOUD TASKS section is shown: enabled, and there is something of Codex Cloud
/// to show (tasks from the last list, a routine that submits to Codex Cloud, or a task
/// created through Ferrum).
pub fn codex_visible(wb: &Workbench) -> bool {
    let s = &wb.agent.custom.routines;
    codex_enabled(wb)
        && (s.cloud.tasks.as_ref().and_then(|t| t.as_ref().ok()).is_some_and(|t| !t.is_empty())
            || s.list.iter().any(|r| matches!(r.place, ferrum_agent::routines::Where::CodexCloud { .. }))
            || s.cloud.codex_created)
}

/// How the CLAUDE CODE (CLAUDE.AI) section shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudeVis {
    Hidden,
    /// Enabled, never refreshed: one row offering the Refresh (it costs tokens).
    Compact,
    Shown,
}

pub fn claude_vis(wb: &Workbench) -> ClaudeVis {
    if !claude_enabled(wb) {
        return ClaudeVis::Hidden;
    }
    let c = &wb.agent.custom.routines.cloud;
    match (&c.claude, c.claude_count) {
        // an answer Ferrum could not read is shown (read-only), an empty list hides it
        (Some(l), _) => match &l.routines {
            Ok(v) if v.is_empty() => ClaudeVis::Hidden,
            _ => ClaudeVis::Shown,
        },
        (None, Some(0)) => ClaudeVis::Hidden,
        (None, Some(_)) => ClaudeVis::Shown,
        (None, None) => ClaudeVis::Compact,
    }
}

fn state_file() -> PathBuf {
    super::store().dir.join("cloud-state.json")
}

/// Read the persisted part (startup; a tiny file, absent until something was saved).
pub fn load_state(wb: &mut Workbench) {
    let Ok(t) = ferrum_agent::routines::store::read_private(&state_file()) else { return };
    let v: Value = serde_json::from_str(&t).unwrap_or(Value::Null);
    let c = &mut st(wb).cloud;
    c.codex_created = v.get("codexCreated").and_then(Value::as_bool).unwrap_or(false);
    c.claude_count = v.get("claudeCount").and_then(Value::as_u64).map(|n| n as usize);
}

fn save_state(wb: &mut Workbench) {
    let c = &st(wb).cloud;
    let v = json!({"codexCreated": c.codex_created, "claudeCount": c.claude_count});
    let store = super::store();
    let r = ferrum_platform::private::ensure_private_dir(&store.dir).and_then(|_| ferrum_agent::routines::store::write_private(&state_file(), &v.to_string()));
    if let Err(e) = r {
        log::warn!("saving {}: {e}", state_file().display());
    }
}

/// The Agent Customizations view is on screen: Codex Cloud enabled and never listed this
/// session lists once (`codex cloud list`, no tokens, in the background).
pub fn on_view_shown(wb: &mut Workbench) {
    let c = &st(wb).cloud;
    if c.auto_listed || c.tasks.is_some() || c.busy.is_some() || !codex_enabled(wb) || crate::agent::hostfs::folder_is_remote(wb) {
        return;
    }
    st(wb).cloud.auto_listed = true;
    refresh(wb);
}

/// "Routines: Show Codex Cloud Tasks": turn the section on (user setting) and list.
pub fn show_codex(wb: &mut Workbench, cx: &mut Cx) {
    enable(wb, CODEX_ENABLED_KEY);
    st(wb).cloud.auto_listed = true;
    st(wb).cloud.list_reported = true;
    wb.run_command(cx, "workbench.view.agentCustomizations", &json!({}));
    refresh(wb);
}

/// "Routines: Show Claude Code Routines": turn the section on (user setting). Never asks
/// Claude Code by itself (that costs tokens): the section offers the Refresh. After a
/// refresh that returned none it offers it again.
pub fn show_claude(wb: &mut Workbench, cx: &mut Cx) {
    enable(wb, CLAUDE_ENABLED_KEY);
    let c = &mut st(wb).cloud;
    if c.claude.as_ref().is_some_and(|l| l.routines.as_ref().is_ok_and(|v| v.is_empty())) || c.claude_count == Some(0) {
        c.claude = None;
        c.claude_count = None;
        save_state(wb);
    }
    wb.run_command(cx, "workbench.view.agentCustomizations", &json!({}));
}

fn enable(wb: &mut Workbench, key: &str) {
    if user_bool(wb, key) {
        return;
    }
    if let Err(e) = wb.settings.set_user(key, json!(true)) {
        wb.notify(Level::Warning, &format!("{key} could not be saved to your settings ({e:#})."));
    }
}

/// One file of a task's diff: (path, the text in the folder, the text after the hunks).
pub type DiffFile = (String, Option<String>, Result<String, String>);

pub enum CloudMsg {
    List(Result<String, String>),
    Status(String, Result<String, String>),
    Diff { task: String, result: Result<(String, Vec<DiffFile>), String>, then_apply: bool },
    Applied { task: String, root: PathBuf, result: Result<String, String>, files: Vec<FileContent> },
    Exec(Result<String, String>),
    Claude(Result<String, String>),
}

/// Output bound of one command.
const MAX_OUT: usize = 8 << 20;

/// Run `program args` (the shared invocation of `ferrum_platform::cli`: the program as
/// Ferrum's policy resolved it with its `env` interpreter, a PATH without relative, empty or
/// in-folder entries, the stated `cwd`; no shell, stdin closed) with a deadline; the whole
/// process tree is killed at the deadline.
pub fn run_cmd(program: &ferrum_platform::cli::Program, args: &[String], cwd: ferrum_platform::cli::Cwd, timeout: Duration) -> Result<(i32, String, String), String> {
    use std::io::Read;
    let roots: Vec<PathBuf> = match &cwd {
        ferrum_platform::cli::Cwd::Folder(r) => vec![r.clone()],
        _ => Vec::new(),
    };
    let inv = ferrum_platform::cli::invocation(program, args, cwd, &roots, None);
    let mut cmd = inv.command();
    cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let (mut child, tree) = ferrum_platform::process::spawn_contained(&mut cmd).map_err(|e| format!("{}: {e}", program.exec.display()))?;
    let mut readers = Vec::new();
    for s in [child.stdout.take().map(|x| Box::new(x) as Box<dyn Read + Send>), child.stderr.take().map(|x| Box::new(x) as Box<dyn Read + Send>)].into_iter().flatten() {
        readers.push(std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = s.take(MAX_OUT as u64).read_to_end(&mut v);
            String::from_utf8_lossy(&v).into_owned()
        }));
    }
    let end = Instant::now() + timeout;
    let code = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s.code().unwrap_or(-1),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                tree.kill();
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("`{} {}` did not finish within {} s", program.exec.display(), args.first().cloned().unwrap_or_default(), timeout.as_secs()));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let mut outs = readers.into_iter().map(|h| h.join().unwrap_or_default());
    Ok((code, outs.next().unwrap_or_default(), outs.next().unwrap_or_default()))
}

/// The agent's own program, resolved by Ferrum's program policy, with its `env`
/// interpreter (`ferrum_platform::cli`).
fn program(agent: AgentKind) -> Result<ferrum_platform::cli::Program, String> {
    let e = super::headless::entry(agent);
    match ferrum_agent::registry::detect_on(&e, &[], &ferrum_agent::hostops::LocalPrograms).0.installed {
        ferrum_agent::registry::Installed::Yes { program } => ferrum_agent::registry::launch_of(program, &[], &ferrum_agent::registry::resolve_program),
        ferrum_agent::registry::Installed::No { hint } => Err(format!("{} is not installed. {hint}", e.display_name)),
        ferrum_agent::registry::Installed::Refused { reason } => Err(reason),
    }
}


fn job(wb: &mut Workbench, what: &str, f: impl FnOnce() -> CloudMsg + Send + 'static) {
    if crate::features::refused(wb, crate::features::Feature::Agents, "job") {
        return;
    }
    let (tx, waker) = (st(wb).tx.clone(), wb.waker.clone());
    st(wb).cloud.commands.push(what.to_string());
    let _ = std::thread::Builder::new().name("ferrum-routine-cloud".into()).spawn(move || {
        let m = f();
        let _ = tx.send(Msg::Cloud(m));
        waker();
    });
}

fn codex(args: Vec<String>, cwd: ferrum_platform::cli::Cwd, timeout: Duration) -> Result<String, String> {
    let p = program(AgentKind::Codex)?;
    match run_cmd(&p, &args, cwd, timeout)? {
        (0, out, _) => Ok(out),
        (code, out, err) => Err(cloud::failure_reason(code, &out, &err)),
    }
}

fn local_only(wb: &mut Workbench) -> bool {
    if crate::agent::hostfs::folder_is_remote(wb) {
        wb.notify(Level::Info, "Codex Cloud from a WSL window is not supported yet: use a local window (the tasks are the same account's).");
        return false;
    }
    true
}

pub fn refresh(wb: &mut Workbench) {
    if !local_only(wb) || st(wb).cloud.busy.is_some() {
        return;
    }
    st(wb).cloud.busy = Some("Listing Codex Cloud tasks".into());
    job(wb, "codex cloud list --json", || CloudMsg::List(codex(cloud::list_args(None), ferrum_platform::cli::Cwd::Neutral, Duration::from_secs(60))));
}

fn task_arg(a: &Value) -> Option<String> {
    a.get("task").and_then(Value::as_str).filter(|t| cloud::valid_task_id(t)).map(str::to_string)
}

pub fn status(wb: &mut Workbench, task: String) {
    let t = task.clone();
    job(wb, &format!("codex cloud status {task}"), move || CloudMsg::Status(t, codex(cloud::status_args(&task), ferrum_platform::cli::Cwd::Neutral, Duration::from_secs(60))));
}

/// The folder Codex Cloud diffs are applied to (the open folder, trusted).
fn apply_root(wb: &mut Workbench) -> Option<PathBuf> {
    let root = crate::agent::hostfs::root(wb);
    match root {
        Some(r) if wb.is_trusted() && !crate::agent::hostfs::folder_is_remote(wb) => Some(r),
        Some(_) => {
            wb.notify(Level::Warning, "This folder is not trusted: Codex Cloud changes are applied only to a trusted folder.");
            None
        }
        None => {
            wb.notify(Level::Info, "Open the folder to apply the task to.");
            None
        }
    }
}

pub fn diff(wb: &mut Workbench, task: String, then_apply: bool) {
    let root = crate::agent::hostfs::root(wb).filter(|_| !crate::agent::hostfs::folder_is_remote(wb));
    let t = task.clone();
    st(wb).cloud.busy = Some(format!("Fetching the diff of {task}"));
    job(wb, &format!("codex cloud diff {task}"), move || {
        let result = codex(cloud::diff_args(&task), ferrum_platform::cli::Cwd::Neutral, Duration::from_secs(120)).map(|d| {
            // the text before (the folder's file) and after (the hunks applied) of each file
            let files = cloud::split_diff(&d)
                .into_iter()
                .take(20)
                .map(|f| {
                    let before = if f.created { Some(String::new()) } else { root.as_ref().and_then(|r| std::fs::read_to_string(r.join(&f.path)).ok()) };
                    let after = if f.deleted { Ok(String::new()) } else { cloud::apply_hunks(before.as_deref().unwrap_or(""), &f.text) };
                    (f.path, before, after)
                })
                .collect();
            (d, files)
        });
        CloudMsg::Diff { task: t, result, then_apply }
    });
}

fn open_diffs(wb: &mut Workbench, cx: &mut Cx, task: &str, diff: &str, files: &[DiffFile]) {
    let mut opened = 0;
    for (path, before, after) in files.iter().take(10) {
        let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
        if let Ok(after) = after
            && crate::scm::diffdoc::open_titled(wb, cx, &format!("codex-cloud:{task}:{path}"), &format!("{name} (Codex Cloud task {task})"), &name, before.as_deref().unwrap_or(""), after)
        {
            opened += 1;
        }
    }
    if opened == 0 {
        // the hunks do not fit the local files (or no Source Control view): the diff itself
        let doc = wb.docs.open_virtual(&format!("codex-cloud-diff:{task}"), &format!("Codex Cloud task {task}.diff"), "Read-only: a Codex Cloud task's diff");
        let _ = wb.replace_text(doc, &ferrum_text::Rope::from(diff), crate::docs::bus::EditOrigin::Virtual);
        wb.docs.mark_clean(doc);
        let lang = wb.docs.registry.detect(Some(Path::new("task.diff")), None);
        wb.docs.set_language(doc, lang);
        wb.open_doc(cx, doc, crate::workbench::OpenOptions { preview: false, focus: true, ..Default::default() });
    }
}

/// Apply...: the diff first, then a question, then `codex cloud apply` in the folder.
pub fn apply(wb: &mut Workbench, task: String) {
    if !local_only(wb) || apply_root(wb).is_none() {
        return;
    }
    diff(wb, task, true);
}

fn ask_apply(wb: &mut Workbench, task: String, files: Vec<String>) {
    let Some(root) = apply_root(wb) else { return };
    let list = if files.is_empty() { "no files listed".to_string() } else { files.iter().take(8).cloned().collect::<Vec<_>>().join(", ") + if files.len() > 8 { ", ..." } else { "" } };
    let detail = format!("{} file{} in {}: {list}.\n`codex cloud apply {task}` writes them; Review lists the changes afterwards (Codex Cloud task {task}).", files.len(), if files.len() == 1 { "" } else { "s" }, root.display());
    let m = crate::modal::Modal::new(&format!("Apply Codex Cloud task {task} to this folder?"), &detail, &["Apply", "Cancel"], 1, move |wb, _cx, choice| {
        if choice == 0 {
            apply_now(wb, task.clone(), root.clone(), files.clone());
        }
    });
    wb.show_modal(m);
}

/// The gate key a codex process in the open folder needs (the chat's decision for Codex).
fn codex_gate(wb: &Workbench, root: &Path) -> (ferrum_agent::project_config::LaunchProfile, Option<String>) {
    let (_, profile) = crate::agent::guard::family_and_profile(wb, "codex");
    (profile, crate::agent::guard::load_decision(&root.to_string_lossy()))
}

fn apply_now(wb: &mut Workbench, task: String, root: PathBuf, files: Vec<String>) {
    let (profile, accepted) = codex_gate(wb, &root);
    st(wb).cloud.busy = Some(format!("Applying {task}"));
    let t = task.clone();
    job(wb, &format!("codex cloud apply {task}"), move || {
        if let Err(e) = ferrum_agent::routines::run::gate(&root, &profile, accepted.as_deref()) {
            return CloudMsg::Applied { task: t, root, result: Err(format!("{e}: start a Codex chat in this folder once and accept it, then Apply again.")), files: Vec::new() };
        }
        let before: Vec<(String, Option<String>)> = files.iter().map(|f| (f.clone(), std::fs::read_to_string(root.join(f)).ok())).collect();
        let result = codex(cloud::apply_args(&task), ferrum_platform::cli::Cwd::Folder(root.clone()), Duration::from_secs(300));
        let contents = before.into_iter().map(|(path, before)| {
            let after = std::fs::read_to_string(root.join(&path)).ok();
            FileContent { path, before, after, omitted: None }
        }).filter(|f| f.before != f.after).collect();
        CloudMsg::Applied { task: t, root, result, files: contents }
    });
}

pub fn new_task(wb: &mut Workbench) {
    if !local_only(wb) {
        return;
    }
    let Some(root) = apply_root(wb) else { return };
    crate::quick_input::open_prompt(wb, "Codex Cloud environment id (codex cloud exec --env)", "", None, move |wb, _cx, env| {
        let env = env.trim().to_string();
        if env.is_empty() || env.starts_with('-') || env.contains(char::is_whitespace) {
            wb.notify(Level::Warning, "Type the environment id of the task (see `codex cloud` for yours).");
            return;
        }
        let root = root.clone();
        crate::quick_input::open_prompt(wb, "The task for Codex Cloud (Enter submits it: codex cloud exec)", "", None, move |wb, _cx, prompt| {
            if prompt.trim().is_empty() {
                return;
            }
            let (profile, accepted) = codex_gate(wb, &root);
            let root = root.clone();
            let env = env.clone();
            st(wb).cloud.busy = Some("Submitting a Codex Cloud task".into());
            job(wb, "codex cloud exec", move || {
                if let Err(e) = ferrum_agent::routines::run::gate(&root, &profile, accepted.as_deref()) {
                    return CloudMsg::Exec(Err(e));
                }
                CloudMsg::Exec(codex(cloud::exec_args(&env, None, 1, &prompt), ferrum_platform::cli::Cwd::Folder(root), Duration::from_secs(120)))
            });
        });
    });
}

// ------------------------------------------------------------------ Claude Code (claude.ai)

pub fn claude_refresh(wb: &mut Workbench) {
    if st(wb).cloud.claude_busy {
        return;
    }
    st(wb).cloud.claude_busy = true;
    st(wb).cloud.claude_error = None;
    job(wb, "claude -p (list routines)", || {
        let r = (|| {
            let p = program(AgentKind::Claude)?;
            // the flags this claude defines (its help, in the user's home)
            let help = run_cmd(&p, &["--help".to_string()], ferrum_platform::cli::Cwd::Neutral, Duration::from_secs(15)).map(|x| x.1).unwrap_or_default();
            let args = cloud::claude_list_args(&help);
            if let Some(f) = ferrum_agent::launchguard::forbidden_in(&args) {
                return Err(format!("refused: {f}"));
            }
            match run_cmd(&p, &args, ferrum_platform::cli::Cwd::Neutral, Duration::from_secs(180))? {
                (0, out, _) => Ok(out),
                (code, out, err) => Err(format!("Claude Code ended with code {code}: {}", err.lines().chain(out.lines()).find(|l| !l.trim().is_empty()).unwrap_or("no output"))),
            }
        })();
        CloudMsg::Claude(r)
    });
}

pub fn open_site(wb: &mut Workbench) {
    let url = "https://claude.ai/code".to_string();
    let shown = url.clone();
    let m = crate::modal::Modal::new("Do you want Ferrum to open the external website?", &shown, &["Open", "Copy", "Cancel"], 2, move |wb, cx, choice| match choice {
        0 => {
            if !wb.headless && !crate::terminal::open_external(&url) {
                wb.notify(Level::Warning, "The page could not be opened. Copy the address instead.");
            }
        }
        1 => cx.clipboard_set(url.clone()),
        _ => {}
    })
    .safe(1);
    wb.show_modal(m);
}

/// "Ask Claude Code to change...": a new chat with the request in its input (the user
/// edits and sends it).
pub fn ask_change(wb: &mut Workbench, cx: &mut Cx, name: Option<String>) {
    let text = match name.filter(|n| !n.is_empty()) {
        Some(n) => cloud::change_request(&n),
        None => "Change my scheduled Claude Code routines: ".to_string(),
    };
    wb.run_command(cx, "workbench.action.chat.newChat", &json!({"agent": "claude-code"}));
    crate::workbench::views::with_aux_of::<crate::agent::chat::ChatView, _>(wb, crate::agent::VIEW_ID, |v, _| v.set_input(&text));
    cx.request_redraw();
}

// ------------------------------------------------------------------ answers

pub fn on_msg(wb: &mut Workbench, cx: &mut Cx, m: CloudMsg) {
    let c = &mut st(wb).cloud;
    match m {
        CloudMsg::List(r) => {
            c.busy = None;
            c.raw = None;
            c.tasks = Some(match r {
                Ok(out) => match cloud::parse_list(&out) {
                    Ok(t) => Ok(t),
                    Err(_) => {
                        c.raw = Some(out.chars().take(4000).collect());
                        Ok(Vec::new())
                    }
                },
                Err(e) => Err(e),
            });
            // asked for by the command: say why the section stays hidden
            if std::mem::take(&mut c.list_reported) && !codex_visible(wb) {
                let c = &st(wb).cloud;
                let msg = match &c.tasks {
                    Some(Err(e)) => format!("Codex Cloud tasks could not be listed: {e}"),
                    _ if c.raw.is_some() => "codex cloud list did not answer with the JSON Ferrum reads; the section stays hidden.".to_string(),
                    _ => "No Codex Cloud tasks: the section stays hidden until there are some (Routines: Show Codex Cloud Tasks lists again).".to_string(),
                };
                wb.notify(Level::Info, &msg);
            }
        }
        CloudMsg::Status(task, r) => {
            let text = match r {
                Ok(o) => o.trim().to_string(),
                Err(e) => e,
            };
            c.status.insert(task, text);
        }
        CloudMsg::Diff { task, result, then_apply } => {
            c.busy = None;
            match result {
                Ok((d, files)) => {
                    c.diffs.insert(task.clone(), d.clone());
                    open_diffs(wb, cx, &task, &d, &files);
                    if then_apply {
                        let names = files.iter().map(|f| f.0.clone()).collect();
                        ask_apply(wb, task, names);
                    }
                }
                Err(e) => wb.notify(Level::Error, &e),
            }
        }
        CloudMsg::Applied { task, root, result, files } => {
            c.busy = None;
            match result {
                Ok(out) => {
                    c.applied.push(task.clone());
                    let summary = out.lines().find(|l| !l.trim().is_empty()).unwrap_or("Applied.").to_string();
                    wb.notify(Level::Info, &format!("Codex Cloud task {task}: {summary}"));
                    if !files.is_empty() {
                        super::review_ext::show_external(wb, cx, format!("Codex Cloud task {task}"), root, files);
                    }
                }
                Err(e) => wb.notify(Level::Error, &format!("Codex Cloud task {task}: {e}")),
            }
        }
        CloudMsg::Exec(r) => {
            c.busy = None;
            match r {
                Ok(out) => {
                    c.codex_created = true;
                    save_state(wb);
                    let id = cloud::parse_exec(&out);
                    wb.notify(Level::Info, &match id {
                        Some(id) => format!("Submitted to Codex Cloud as {id}."),
                        None => "Submitted to Codex Cloud.".to_string(),
                    });
                    refresh(wb);
                }
                Err(e) => wb.notify(Level::Error, &e),
            }
        }
        CloudMsg::Claude(r) => {
            c.claude_busy = false;
            match r {
                Ok(out) => {
                    let l = cloud::parse_claude_list(&out);
                    // remembered per user: the section shows (or stays hidden) after a restart
                    if let Ok(v) = &l.routines {
                        c.claude_count = Some(v.len());
                    }
                    let none = l.routines.as_ref().is_ok_and(|v| v.is_empty());
                    c.claude = Some(l);
                    save_state(wb);
                    if none && claude_enabled(wb) {
                        wb.notify(Level::Info, "Claude Code reports no routines: the section is hidden (Routines: Show Claude Code Routines offers the Refresh again).");
                    }
                }
                Err(e) => c.claude_error = Some(e),
            }
        }
    }
    cx.request_redraw();
}

// ------------------------------------------------------------------ WSL runs

/// A run of a routine whose folder is in a WSL distribution: through the Ferrum server
/// there (the window's agent host channel of that folder).
pub fn start_remote_run(wb: &mut Workbench, r: &Routine, trigger: Trigger, due: Option<i64>) {
    if crate::features::refused(wb, crate::features::Feature::Agents, "start_remote_run") {
        return;
    }
    let fail = |wb: &mut Workbench, why: &str| {
        let now = super::headless::now_ms();
        let mut rec = RunRecord::new(ferrum_agent::routines::store::new_run_id(now, &st(wb).zone), now, RunStatus::Failed, trigger, due);
        rec.ended_ms = Some(now);
        rec.reason = Some(why.to_string());
        let _ = super::store().put_run(&r.id, &rec);
        let _ = super::store().write_transcript(&r.id, &rec.id, &format!("Not run: {why}\n"));
        let _ = st(wb).tx.send(Msg::RunEnded { id: r.id.clone() });
    };
    let same = crate::agent::hostfs::folder_is_remote(wb) && crate::agent::hostfs::root(wb).is_some_and(|p| p.to_string_lossy() == r.folder);
    if !same || !wb.is_trusted() {
        fail(wb, &format!("This routine's folder is in {}: it runs from a trusted WSL window of {} (through the Ferrum server there).", r.host.as_deref().unwrap_or("WSL"), r.folder));
        return;
    }
    let Some(remote) = crate::agent::ensure_remote(wb) else {
        fail(wb, "The WSL distribution is not connected.");
        return;
    };
    if !wb.host.conn().is_some_and(|c| c.server_has(ferrum_remote::version::CAP_AGENT_ROUTINES)) {
        fail(wb, "The Ferrum server in the distribution is older than this window: reconnect to update it.");
        return;
    }
    let id_agent = r.agent.id();
    let (_, profile) = crate::agent::guard::family_and_profile(wb, id_agent);
    let decision = format!("{}:{}", wb.host.key_prefix().unwrap_or_default(), r.folder);
    let accepted = crate::agent::guard::load_decision(&decision);
    let limits = wb.agent.settings.claude_options(id_agent).limits;
    let req = json!({"routine": r.to_json(), "profile": profile.tag, "accepted": accepted, "limits": {"userSettingsOnly": limits.user_settings_only, "noHooks": limits.no_hooks}});
    let (tx, waker, r2, zone) = (st(wb).tx.clone(), wb.waker.clone(), r.clone(), st(wb).zone.clone());
    let _ = std::thread::Builder::new().name("ferrum-routine-remote".into()).spawn(move || {
        let store = super::store();
        let now = super::headless::now_ms();
        let run_id = ferrum_agent::routines::store::new_run_id(now, &zone);
        let lock = store.lock_run(&r2.id).ok().flatten();
        let mut rec = RunRecord::new(run_id, now, RunStatus::Running, trigger, due);
        let _ = store.put_run(&r2.id, &rec);
        rec.status = RunStatus::Failed;
        let out = match remote.host.routine(&req.to_string(), Duration::from_secs(5 * 3600)) {
            Ok(a) => ferrum_agent::routines::run::outcome_from_json(&serde_json::from_str::<Value>(&a).unwrap_or(Value::Null)),
            Err(e) => ferrum_agent::routines::run::RunOutcome { status: Some(RunStatus::Failed), reason: Some(e.clone()), transcript: format!("Not run: {e}\n"), ..Default::default() },
        };
        super::headless::finish(&store, &r2, rec, out);
        drop(lock);
        let _ = tx.send(Msg::RunEnded { id: r2.id.clone() });
        waker();
    });
}

pub fn register_commands(wb: &mut Workbench) {
    let c = &mut wb.commands;
    c.register(Command::new("codexCloud.refresh", "Codex Cloud: Refresh Tasks", |wb, _cx, _| refresh(wb)).category(super::CATEGORY));
    c.register(Command::new("codexCloud.newTask", "Codex Cloud: New Cloud Task...", |wb, _cx, _| new_task(wb)).category(super::CATEGORY));
    c.register(Command::new("codexCloud.status", "Codex Cloud: Show Status", |wb, _cx, a| {
        if let Some(t) = task_arg(a) {
            status(wb, t);
        }
    }).hidden());
    c.register(Command::new("codexCloud.diff", "Codex Cloud: Show Diff", |wb, _cx, a| {
        if let Some(t) = task_arg(a) {
            diff(wb, t, false);
        }
    }).hidden());
    c.register(Command::new("codexCloud.apply", "Codex Cloud: Apply...", |wb, _cx, a| {
        if let Some(t) = task_arg(a) {
            apply(wb, t);
        }
    }).hidden());
    c.register(Command::new("codexCloud.open", "Codex Cloud: Open in Browser", |wb, cx, a| {
        let url = task_arg(a).and_then(|t| st(wb).cloud.tasks.as_ref().and_then(|x| x.as_ref().ok()).and_then(|x| x.iter().find(|y| y.id == t)).and_then(|y| y.url.clone()));
        if let Some(u) = url.filter(|u| u.starts_with("https://")) {
            let m = crate::modal::Modal::new("Do you want Ferrum to open the external website?", &u.clone(), &["Open", "Copy", "Cancel"], 2, move |wb, cx, choice| match choice {
                0 => {
                    if !wb.headless {
                        let _ = crate::terminal::open_external(&u);
                    }
                }
                1 => cx.clipboard_set(u.clone()),
                _ => {}
            })
            .safe(1);
            wb.show_modal(m);
        }
        let _ = cx;
    }).hidden());
    c.register(Command::new("routines.showCodexCloud", "Show Codex Cloud Tasks", |wb, cx, _| show_codex(wb, cx)).category(super::CATEGORY));
    c.register(Command::new("routines.showClaudeRoutines", "Show Claude Code Routines", |wb, cx, _| show_claude(wb, cx)).category(super::CATEGORY));
    c.register(Command::new("claudeRoutines.refresh", "Claude Code Routines: Refresh (uses a few tokens)", |wb, _cx, _| claude_refresh(wb)).category(super::CATEGORY));
    c.register(Command::new("claudeRoutines.openSite", "Claude Code Routines: Open claude.ai", |wb, _cx, _| open_site(wb)).category(super::CATEGORY));
    c.register(Command::new("claudeRoutines.askChange", "Claude Code Routines: Ask Claude Code to Change...", |wb, cx, a| ask_change(wb, cx, a.get("name").and_then(Value::as_str).map(str::to_string))).category(super::CATEGORY));
}

pub fn dump(wb: &Workbench) -> Value {
    let c = &wb.agent.custom.routines.cloud;
    json!({
        "tasks": c.tasks.as_ref().map(|t| match t {
            Ok(v) => json!(v.iter().map(|x| json!({"id": x.id, "title": x.title, "status": x.status})).collect::<Vec<_>>()),
            Err(e) => json!({"error": e}),
        }),
        "raw": c.raw, "busy": c.busy, "status": c.status, "diffs": c.diffs.keys().collect::<Vec<_>>(),
        "claude": c.claude.as_ref().map(|l| match &l.routines {
            Ok(v) => json!({"routines": v.iter().map(|x| json!({"name": x.name, "schedule": x.schedule, "next": x.next_run, "last": x.last_status})).collect::<Vec<_>>(), "cost": l.cost_usd}),
            Err(raw) => json!({"raw": raw}),
        }),
        "claudeBusy": c.claude_busy, "claudeError": c.claude_error,
        "codexEnabled": codex_enabled(wb), "claudeEnabled": claude_enabled(wb),
        "codexVisible": codex_visible(wb),
        "claudeVisibility": match claude_vis(wb) { ClaudeVis::Hidden => "hidden", ClaudeVis::Compact => "compact", ClaudeVis::Shown => "shown" },
        "claudeCount": c.claude_count, "codexCreated": c.codex_created, "autoListed": c.auto_listed,
        // what the view shows: section headers and clickable lines
        "sections": super::view::rows(wb, &[], None, 80).iter().filter_map(|r| match r {
            super::view::RRow::Header(sec, n) => Some(format!("{} ({n})", sec.title())),
            super::view::RRow::Link(l, _, _) => Some(l.clone()),
            _ => None,
        }).collect::<Vec<_>>(),
        "commands": c.commands, "applied": c.applied,
    })
}
/// Test entry (`workbench.test.featureEntry`): the cloud job and the remote run, called directly.
pub(crate) fn entry_probe(wb: &mut Workbench, r: &Routine) {
    job(wb, "probe", || CloudMsg::Exec(Err("test".into())));
    start_remote_run(wb, r, Trigger::Manual, None);
}

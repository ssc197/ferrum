//! The chat's first-run flow (VS Code: the Chat view's setup state): while no agent has
//! been chosen for this user, the chat view shows a short welcome with the agents and
//! their state, and choosing one leads to the chat, to that agent's own sign-in (run in
//! Ferrum's terminal, in front of the user) or to its install instructions.
//!
//! Rules kept here:
//! * no probe runs unless agents are available in this window (`unavailable`): in a
//!   Restricted-Mode folder the welcome only says that agents need a trusted folder and
//!   offers Manage Workspace Trust;
//! * the state of every row comes from the detection thread (`ensure_detect`), never from
//!   the UI thread;
//! * sign-in is the agent's OWN command (`registry::setup`), started directly (no shell)
//!   in a terminal tab the user sees and controls; Ferrum never sees what is typed there.
//!   The sign-in state is checked again when that command exits, when the window gets the
//!   focus back while the sign-in step is shown, or when the user presses "I've Signed
//!   In": events only, no timer;
//! * nothing is downloaded or installed by Ferrum: the install step shows the vendor's
//!   command as text to copy and opens the vendor's page only after a confirmation.
//!
//! The choice is the USER setting `ferrum.agent.defaultAgent` (remembered per user);
//! "Chat: Choose Agent..." shows the welcome again.

use serde_json::{Value, json};

use super::{Avail, Unavailable};
use crate::notify::Level;
use crate::workbench::Workbench;
use ferrum_agent::registry;
use ferrum_gfx::Cx;

/// Which page of the flow the chat shows instead of the transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Screen {
    /// Agents cannot run in this window at all (no probe runs).
    Blocked(Unavailable),
    /// The list of agents.
    List,
    SignIn(String),
    Install(String),
    Unusable(String),
}

impl Screen {
    pub fn name(&self) -> &'static str {
        match self {
            Screen::Blocked(_) => "blocked",
            Screen::List => "list",
            Screen::SignIn(_) => "signIn",
            Screen::Install(_) => "install",
            Screen::Unusable(_) => "unusable",
        }
    }

    pub fn agent(&self) -> Option<&str> {
        match self {
            Screen::SignIn(a) | Screen::Install(a) | Screen::Unusable(a) => Some(a),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowState {
    Checking,
    Ready,
    SignInNeeded,
    NotInstalled,
    /// Installed, but not usable in this window: why.
    NotUsable(String),
}

impl RowState {
    /// The short state shown at the right of the row.
    pub fn label(&self) -> &'static str {
        match self {
            RowState::Checking => "Checking\u{2026}",
            RowState::Ready => "Ready",
            RowState::SignInNeeded => "Sign-in needed",
            RowState::NotInstalled => "Not installed",
            RowState::NotUsable(_) => "Not usable here",
        }
    }

    /// The line under the agent's name.
    pub fn detail(&self) -> String {
        match self {
            RowState::Checking => "Looking for it on this computer".into(),
            RowState::Ready => "Installed and signed in".into(),
            RowState::SignInNeeded => "Installed. Sign in to use it".into(),
            RowState::NotInstalled => "Not found on this computer".into(),
            RowState::NotUsable(why) => first_sentence(why),
        }
    }
}

fn first_sentence(s: &str) -> String {
    let s = s.trim();
    let cut = s.find(". ").map(|i| i + 1).unwrap_or(s.len()).min(140);
    let mut end = cut.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = s[..end].to_string();
    if end < s.len() && !out.ends_with('.') {
        out.push('\u{2026}');
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub name: String,
    pub state: RowState,
    /// The state as shown at the right of the row: with the host the agents were looked
    /// for on when that is not this machine ("Ready (WSL: Ubuntu)").
    pub shown: String,
}

/// The flow's state (per window).
#[derive(Clone, Debug, Default)]
pub struct Welcome {
    /// "Chat: Choose Agent..." asked for the list although an agent is chosen.
    pub forced: bool,
    /// The page the user went to from the list (`None`: the list).
    pub step: Option<Screen>,
    /// A line about the last check ("still not signed in", "the sign-in command ended with
    /// code 1"), shown on the step.
    pub note: Option<String>,
    /// The agent the next detection result is for: when it comes back Ready the agent is
    /// chosen and the chat opens.
    pub proceed: Option<String>,
    /// The agent whose sign-in command runs in the terminal.
    pub signing_in: Option<String>,
    /// Sign-in commands started, install pages opened (tests, diagnostics).
    pub sign_ins: u64,
    pub opened: Vec<String>,
}

/// The state of `id`'s row (from what detection found; nothing is run here).
pub fn row_state(wb: &Workbench, id: &str) -> RowState {
    if super::termchat::is_terminal(id) {
        return super::termchat::agent_row_state(wb, id);
    }
    match wb.agent.avail.get(id) {
        None | Some(Avail::Unknown) | Some(Avail::Detecting) => RowState::Checking,
        Some(Avail::Ready { .. }) => match wb.agent.unsupported.get(id) {
            Some(why) => RowState::NotUsable(why.clone()),
            None => RowState::Ready,
        },
        Some(Avail::NotSignedIn { .. }) => RowState::SignInNeeded,
        Some(Avail::NotInstalled { .. }) => RowState::NotInstalled,
        Some(Avail::Refused { reason }) => RowState::NotUsable(reason.clone()),
    }
}

pub fn rows(wb: &Workbench) -> Vec<Row> {
    let host = super::host_label(wb);
    let mut rows: Vec<Row> = wb
        .agent
        .entries
        .iter()
        .map(|e| {
            let state = row_state(wb, &e.id);
            let shown = match (&host, &state) {
                // while it is being checked there is nothing to say about the host yet
                (Some(h), s) if *s != RowState::Checking => format!("{} ({h})", s.label()),
                (_, s) => s.label().to_string(),
            };
            Row { id: e.id.clone(), name: e.display_name.clone(), state, shown }
        })
        .collect();
    // the terminal agents of the user settings after them (none while the feature is off)
    rows.extend(super::termchat::rows(wb));
    rows
}

/// The row Enter starts with when the list appears: the first Ready agent (the only one,
/// when exactly one is ready), else the first row.
/// A terminal agent's row is never the one Enter starts with: it starts when it is picked.
pub fn preselected(rows: &[Row]) -> Option<&Row> {
    let mut acp = rows.iter().filter(|r| !super::termchat::is_terminal(&r.id));
    acp.clone().find(|r| r.state == RowState::Ready).or(acp.next())
}

/// What the chat shows instead of the transcript, if anything.
pub fn screen(wb: &Workbench) -> Option<Screen> {
    if let Some(u) = super::unavailable(wb) {
        return Some(Screen::Blocked(u));
    }
    let w = &wb.agent.welcome;
    if w.forced || !wb.agent.settings.default_chosen {
        return Some(w.step.clone().unwrap_or(Screen::List));
    }
    // An agent is chosen: its own step while it cannot be used yet (and is not running).
    let sel = &wb.agent.selected;
    if wb.agent.conns.contains_key(sel) {
        return None;
    }
    match row_state(wb, sel) {
        RowState::SignInNeeded => Some(Screen::SignIn(sel.clone())),
        RowState::NotInstalled => Some(Screen::Install(sel.clone())),
        RowState::NotUsable(_) if matches!(wb.agent.avail.get(sel), Some(Avail::Refused { .. })) => Some(Screen::Unusable(sel.clone())),
        _ => None,
    }
}

/// A row was chosen.
pub fn pick(wb: &mut Workbench, cx: &mut Cx, id: &str) {
    wb.agent.welcome.note = None;
    wb.agent.welcome.proceed = None;
    if super::termchat::is_terminal(id) {
        // a terminal chat of its own (the first-run dialog, the gate); no Install step (it would
        // name the raw id) and no change of the default agent
        super::termchat::new_chat(wb, cx, id);
        wb.agent.chat_dirty = true;
        return;
    }
    match row_state(wb, id) {
        RowState::Ready => choose(wb, id),
        RowState::SignInNeeded => wb.agent.welcome.step = Some(Screen::SignIn(id.to_string())),
        RowState::NotInstalled => wb.agent.welcome.step = Some(Screen::Install(id.to_string())),
        RowState::NotUsable(_) => wb.agent.welcome.step = Some(Screen::Unusable(id.to_string())),
        RowState::Checking => {}
    }
    wb.agent.chat_dirty = true;
}

/// `id` becomes the user's agent: the user setting is written, the welcome gives way to
/// the empty chat with the input focused.
pub fn choose(wb: &mut Workbench, id: &str) {
    if wb.agent.entry(id).is_none() {
        return;
    }
    // the first-run list (and Choose Agent...) adds the agent it chose
    super::added::add(wb, id);
    if let Err(e) = wb.settings.set_user("ferrum.agent.defaultAgent", json!(id)) {
        // The chat still opens for this window; the choice is asked again next time.
        wb.notify(Level::Warning, &format!("The agent choice could not be saved to your settings ({e:#}). It applies to this window only."));
    }
    super::reload_settings(wb);
    wb.agent.settings.default_chosen = true;
    wb.agent.selected = id.to_string();
    wb.agent.welcome = Welcome { sign_ins: wb.agent.welcome.sign_ins, opened: std::mem::take(&mut wb.agent.welcome.opened), ..Default::default() };
    wb.agent.focus_input = true;
    wb.agent.chat_dirty = true;
}

/// Back to the list.
pub fn back(wb: &mut Workbench) {
    let w = &mut wb.agent.welcome;
    w.step = None;
    w.note = None;
    w.proceed = None;
    // a chosen agent that cannot be used: the list is what "another agent" means
    w.forced = true;
    wb.agent.chat_dirty = true;
}

/// "Chat: Choose Agent...": the list again.
pub fn reopen(wb: &mut Workbench, cx: &mut Cx) {
    wb.agent.welcome.forced = true;
    wb.agent.welcome.step = None;
    wb.agent.welcome.note = None;
    super::open_chat(wb, cx);
    wb.agent.focus_input = false;
    wb.agent.chat_dirty = true;
}

/// The setup facts of `id` for the host the agent runs on: a WSL window's agent runs in
/// the distribution (Linux), whatever this machine is.
pub fn agent_setup(wb: &Workbench, id: &str) -> Option<registry::Setup> {
    registry::setup_for(id, cfg!(windows) && !super::hostfs::folder_is_remote(wb))
}

/// Where a sign-in runs: `Ok(None)` this machine (a local folder); `Ok(Some(home))` the
/// remote host's terminal, in the user's home there (a WSL window: ALWAYS there, the agent
/// and its credentials live in the distribution); `Err` (a plain message) when the remote
/// home is not known: nothing is run on this machine instead.
pub fn sign_in_place(remote: bool, home: Option<ferrum_remote::RemotePath>, label: &str) -> Result<Option<ferrum_remote::RemotePath>, String> {
    match (remote, home) {
        (false, _) => Ok(None),
        (true, Some(h)) => Ok(Some(h)),
        (true, None) => Err(format!("Ferrum does not know your home folder in {label} yet, so it did not start the sign-in. Open a terminal in {label}, run the command below there, then press I've Signed In.")),
    }
}

/// The agent's own sign-in command: (program, arguments), resolved with Ferrum's program
/// policy (outside the folder; an `env` script through its resolved interpreter), exactly
/// as the detection probe is.
pub fn sign_in_command(wb: &Workbench, id: &str) -> Result<(std::path::PathBuf, Vec<String>), String> {
    own_command(wb, id, |s| s.sign_in_args)
}

/// One of the agent's own commands (`args_of` its setup facts), resolved as [`sign_in_command`]
/// says.
pub fn own_command(wb: &Workbench, id: &str, args_of: fn(&registry::Setup) -> &'static [&'static str]) -> Result<(std::path::PathBuf, Vec<String>), String> {
    let setup = agent_setup(wb, id).ok_or("this agent has no sign-in command Ferrum knows; use the agent's own instructions")?;
    let entry = wb.agent.entry(id).ok_or("unknown agent")?;
    let program = match (&entry.sign_in, &entry.kind) {
        (Some(p), _) => p.program.clone(),
        (None, registry::AgentKind::Native { program, .. }) => program.clone(),
        _ => return Err("this agent has no sign-in command".into()),
    };
    let args: Vec<String> = args_of(&setup).iter().map(|s| s.to_string()).collect();
    if super::hostfs::folder_is_remote(wb) {
        // A WSL window: the program as the SERVER resolved it at detection (its own
        // program policy, the distribution's login PATH), with the interpreter it named.
        // Nothing is looked up on this machine and nothing is asked of the link here.
        let r = super::hostfs::remote(wb).ok_or("the remote host is not connected")?;
        let mut launch = r.launch_of(&registry::program_ref(&program, false)).ok_or_else(|| format!("`{program}` was not found on {}", r.label))?;
        let prog = std::path::PathBuf::from(launch.remove(0));
        launch.extend(args);
        return Ok((prog, launch));
    }
    let roots: Vec<std::path::PathBuf> = super::hostfs::root_display(wb).into_iter().collect();
    // the shared program rule (`ferrum_platform::cli`): the policy, the `env` interpreter,
    // then the sign-in args; the terminal runs it in the neutral directory (below)
    let l = registry::local_launch(&program, &roots)?.with_fixed(&args);
    Ok((l.exec, l.pre.iter().map(|a| a.to_string_lossy().into_owned()).collect()))
}

/// "Sign In to <agent>": run the agent's own sign-in command in a terminal tab.
pub fn sign_in(wb: &mut Workbench, cx: &mut Cx, id: &str) {
    if super::unavailable(wb).is_some() {
        return;
    }
    let name = wb.agent.display_name(id);
    // a WSL window: always in the distribution's terminal, in the user's home there
    let remote = super::hostfs::folder_is_remote(wb);
    let home = super::hostfs::remote(wb).and_then(|r| r.home.as_deref().and_then(super::remote::to_remote));
    let remote_cwd = match sign_in_place(remote, home, &wb.host.label()) {
        Ok(c) => c,
        Err(why) => {
            wb.agent.welcome.note = Some(why);
            wb.agent.chat_dirty = true;
            return;
        }
    };
    match sign_in_command(wb, id) {
        Ok((program, args)) => {
            let task = crate::terminal::Task {
                program: program.to_string_lossy().into_owned(),
                args,
                // the user's home, never the folder: a CLI reads project configuration from
                // its working directory
                cwd: registry::neutral_dir(),
                title: format!("Sign in: {name}"),
                tag: format!("agent.signin.{id}"),
                remote_cwd,
            };
            if crate::terminal::run_task(wb, cx, task) {
                wb.agent.welcome.signing_in = Some(id.to_string());
                wb.agent.welcome.sign_ins += 1;
                wb.agent.welcome.note = Some(format!("{name}'s sign-in is running in the terminal. Follow its steps there."));
            } else {
                wb.agent.welcome.note = Some("The terminal could not be opened. Run the command in a terminal of your own, then press I've Signed In.".into());
            }
        }
        Err(e) => wb.agent.welcome.note = Some(format!("The sign-in command could not be started: {e}. Run it in a terminal of your own, then press I've Signed In.")),
    }
    wb.agent.chat_dirty = true;
}

/// Check `id` again (a fresh detection off the UI thread); when it comes back Ready the
/// agent is chosen and the chat opens.
pub fn check_again(wb: &mut Workbench, id: &str) {
    wb.agent.welcome.proceed = Some(id.to_string());
    wb.agent.welcome.note = Some("Checking\u{2026}".into());
    super::ensure_detect(wb, true);
    wb.agent.chat_dirty = true;
}

/// A terminal command Ferrum started exited (`tag`, exit code; `None`: it could not run).
pub fn task_exited(wb: &mut Workbench, tag: &str, code: Option<i32>) {
    let Some(id) = tag.strip_prefix("agent.signin.") else { return };
    if wb.agent.welcome.signing_in.as_deref() != Some(id) {
        return;
    }
    wb.agent.welcome.signing_in = None;
    check_again(wb, id);
    if code != Some(0) {
        // said after the check, when the agent still is not signed in
        wb.agent.welcome.note = Some(match code {
            Some(c) => format!("The sign-in command ended with code {c}. Checking\u{2026}"),
            None => "The sign-in was closed before it finished. Checking\u{2026}".into(),
        });
    }
}

/// The window got the focus back (the user returns from the browser a sign-in opened).
pub fn window_focused(wb: &mut Workbench) {
    if !wb.agent.installed || !super::chat_visible(wb) {
        return;
    }
    if let Some(Screen::SignIn(id)) = screen(wb)
        && wb.agent.welcome.sign_ins > 0
        && wb.agent.welcome.proceed.is_none()
    {
        check_again(wb, &id);
    }
}

/// Detection results arrived.
pub fn detected(wb: &mut Workbench) {
    let Some(id) = wb.agent.welcome.proceed.take() else { return };
    let name = wb.agent.display_name(&id);
    match row_state(wb, &id) {
        RowState::Ready => choose(wb, &id),
        RowState::SignInNeeded => {
            let ended = wb.agent.welcome.note.as_deref().and_then(|n| n.strip_suffix(" Checking\u{2026}")).map(|n| format!("{n} ")).unwrap_or_default();
            wb.agent.welcome.note = Some(format!("{ended}{name} still reports that you are not signed in."));
            if wb.agent.welcome.forced || !wb.agent.settings.default_chosen {
                wb.agent.welcome.step = Some(Screen::SignIn(id));
            }
        }
        RowState::NotInstalled => {
            wb.agent.welcome.note = Some(format!("{name} was still not found. If you just installed it, close every Ferrum window and start Ferrum again, so that it sees the updated PATH."));
            if wb.agent.welcome.forced || !wb.agent.settings.default_chosen {
                wb.agent.welcome.step = Some(Screen::Install(id));
            }
        }
        RowState::NotUsable(_) => {
            wb.agent.welcome.note = None;
            if wb.agent.welcome.forced || !wb.agent.settings.default_chosen {
                wb.agent.welcome.step = Some(Screen::Unusable(id));
            }
        }
        RowState::Checking => wb.agent.welcome.proceed = Some(id),
    }
    wb.agent.chat_dirty = true;
}

/// "Open Install Page": the vendor's page, after the user confirms the address (it leaves
/// Ferrum for the browser). Only `https` addresses from `registry::setup`.
pub fn open_install_page(wb: &mut Workbench, id: &str) {
    let Some(setup) = agent_setup(wb, id) else { return };
    let url = setup.install_url.to_string();
    let shown = url.clone();
    let m = crate::modal::Modal::new("Do you want Ferrum to open the external website?", &shown, &["Open", "Copy", "Cancel"], 2, move |wb, cx, choice| match choice {
        0 => {
            wb.agent.welcome.opened.push(url.clone());
            // scripted runs never start a browser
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

pub fn dump(wb: &Workbench) -> Value {
    let w = &wb.agent.welcome;
    let sc = screen(wb);
    let rows = rows(wb);
    json!({
        "screen": sc.as_ref().map(Screen::name),
        "agent": sc.as_ref().and_then(|s| s.agent().map(str::to_string)),
        "chosen": wb.agent.settings.default_chosen,
        "forced": w.forced,
        "note": w.note,
        "proceed": w.proceed,
        "signingIn": w.signing_in,
        "signIns": w.sign_ins,
        "opened": w.opened,
        "preselected": preselected(&rows).map(|r| r.id.clone()),
        "rows": rows.iter().map(|r| json!({"id": r.id, "name": r.name, "state": r.state.label(), "shown": r.shown, "detail": r.state.detail()})).collect::<Vec<_>>(),
        "signInCommand": sc.as_ref().and_then(|s| s.agent()).and_then(|a| agent_setup(wb, a)).map(|s| s.sign_in_command),
        "installCommand": sc.as_ref().and_then(|s| s.agent()).and_then(|a| agent_setup(wb, a)).map(|s| s.install_command),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, state: RowState) -> Row {
        Row { id: id.into(), name: id.into(), shown: state.label().to_string(), state }
    }

    #[test]
    fn the_first_ready_agent_is_preselected() {
        let r = vec![row("a", RowState::SignInNeeded), row("b", RowState::Ready), row("c", RowState::Ready)];
        assert_eq!(preselected(&r).map(|r| r.id.as_str()), Some("b"));
        let r = vec![row("a", RowState::NotInstalled), row("b", RowState::SignInNeeded)];
        assert_eq!(preselected(&r).map(|r| r.id.as_str()), Some("a"), "nothing ready: the first row");
        assert!(preselected(&[]).is_none());
    }

    #[test]
    fn row_texts_are_short_and_plain() {
        for s in [RowState::Checking, RowState::Ready, RowState::SignInNeeded, RowState::NotInstalled, RowState::NotUsable("x".into())] {
            assert!(s.label().len() <= 16 && !s.label().contains('`'), "{s:?}");
            assert!(s.detail().len() <= 141, "{s:?}");
        }
        let long = "claude 1.0.0 cannot be started with Ferrum's launch limits: it does not list --setting-sources. Update Claude Code, or turn on a setting.";
        assert_eq!(RowState::NotUsable(long.into()).detail(), "claude 1.0.0 cannot be started with Ferrum's launch limits: it does not list --setting-sources.");
    }

    /// The commands are the agents' own, as their help prints them (`claude auth --help`:
    /// `login`; `codex login --help`), and nothing but text and an https page for installing.
    #[test]
    fn setup_commands_are_the_agents_own() {
        let c = registry::setup("claude-code").unwrap();
        assert_eq!((c.sign_in_command, c.sign_in_args), ("claude auth login", &["auth", "login"][..]));
        let x = registry::setup("codex").unwrap();
        assert_eq!((x.sign_in_command, x.sign_in_args), ("codex login", &["login"][..]));
        for s in [c, x] {
            assert!(s.install_url.starts_with("https://") && !s.install_url.contains(char::is_whitespace));
            assert!(!s.install_command.is_empty());
        }
        assert!(registry::setup("my-agent").is_none(), "a user-defined agent has no built-in setup");
    }

    /// The install command is the one of the host the agent runs on (a WSL window of
    /// the Windows editor: the distribution's Linux command, never PowerShell).
    #[test]
    fn the_install_command_is_the_agent_hosts() {
        assert_eq!(registry::setup_for("claude-code", true).unwrap().install_command, "irm https://claude.ai/install.ps1 | iex");
        let linux = registry::setup_for("claude-code", false).unwrap().install_command;
        assert_eq!(linux, "curl -fsSL https://claude.ai/install.sh | bash");
        assert_eq!(registry::setup("claude-code").unwrap().install_command, if cfg!(windows) { "irm https://claude.ai/install.ps1 | iex" } else { linux });
    }

    /// In a WSL window the sign-in ALWAYS runs in the distribution's terminal; with
    /// the remote home unknown nothing runs on this machine, a plain message says what to do.
    #[test]
    fn a_remote_sign_in_never_runs_on_this_machine() {
        let home = ferrum_remote::RemotePath::parse("/home/me").unwrap();
        assert_eq!(sign_in_place(false, None, "WSL: Ubuntu"), Ok(None));
        assert_eq!(sign_in_place(true, Some(home.clone()), "WSL: Ubuntu"), Ok(Some(home)));
        let e = sign_in_place(true, None, "WSL: Ubuntu").unwrap_err();
        assert!(e.contains("did not start the sign-in") && e.contains("Open a terminal in WSL: Ubuntu"), "{e}");
    }
}

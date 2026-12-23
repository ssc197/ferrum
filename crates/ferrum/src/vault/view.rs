//! Painting the rows of the Vault side bar view (`vault/sidebar.rs`):
//! the header, the template / project / environment rows with their state marks and
//! counts, the banner, link and detail rows; the clicks on them. The view owns the layout
//! and the scrolling and paints only the visible rows through [`paint_row`].
//!
//! The selection has one owner, the view: [`prepare`] mirrors it into `Tree.selected` at each
//! paint, and a command that selects a row (`vault.test.select`) leaves a
//! `Tree.select_request` the view takes before that.

use super::tree::{CKind, CRow, CState, Extra, PaintedRow, TreeInput};
use crate::icons::{self, Icon};
use crate::menu::MenuEntry;
use crate::view_kit;
use crate::workbench::Workbench;
use ferrum_vault::filter::Filter;
use ferrum_vault::model::{Auth, FolderState, Folders, Instance, Reads, Reference, Template};
use ferrum_vault::service::Snapshot;
use ferrum_gfx::{Color, Cx, FontId, Key, Modifiers, Point, Rect, Scene};
use serde_json::{Value, json};

/// What a click on the section hits.
#[derive(Clone, Debug, PartialEq)]
pub enum CHit {
    /// One of the view's action buttons (on the filter row).
    HeaderAct(&'static str),
    /// The "New Vault Terminal" button above the list.
    NewTerminal,
    /// A row (its key).
    Row(String),
    Twistie(String),
    /// The Vault in Agent Mode row at the top of the view (it selects it), and its switch.
    AgentModeRow,
    AgentModeSwitch,
    Act(String, CAct),
    Switch(String),
    /// A switch of the selected key's card: the key's name and which one.
    Choice(String, super::card::Choice),
    Link(&'static str, Value),
}

/// A row's inline actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CAct {
    AddInstance,
    ImportKeys,
    Test,
    ReplaceKeys,
    /// A single connection's "Change key..." (the masked box alone).
    ChangeKey,
    ShowLog,
    More,
}

impl CAct {
    /// The command the action runs with `{"key": <row key>}` (More opens the menu instead).
    pub fn command(self) -> &'static str {
        match self {
            CAct::AddInstance => "vault.addInstance",
            CAct::ImportKeys => "vault.importKeys",
            CAct::Test => "vault.test",
            CAct::ReplaceKeys => "vault.replaceKeys",
            CAct::ChangeKey => "vault.changeKey",
            CAct::ShowLog => "vault.showLog",
            CAct::More => "",
        }
    }
}

/// The "..." button (a menu, not a command run).
pub const SECTION_MENU: &str = "vault.sectionMenu";

/// The view's action buttons, left to right (on the filter row): "Add key" first (a button with
/// its words: the way in for a user who just wants a name, an address and a key), then the
/// template form's +, Refresh and More.
const HEADER_ACTS: [(Option<Icon>, &str); 4] = [(None, "vault.addKey"), (Some(Icon::Add), "vault.addTemplate"), (Some(Icon::Refresh), "vault.refresh"), (Some(Icon::Ellipsis), SECTION_MENU)];

/// The "..." button's menu: the vault's form entries by its state (`protect::menu_entries`)
/// between the templates' and the log's.
pub fn section_menu(wb: &Workbench) -> Vec<MenuEntry> {
    let mut out = vec![MenuEntry::item("Add Key...", "vault.addKey"), MenuEntry::item("Add Template with Projects...", "vault.addTemplate"), MenuEntry::Separator];
    let form = super::protect::entries(wb);
    if !form.is_empty() {
        out.extend(form);
        out.push(MenuEntry::Separator);
    }
    out.extend([MenuEntry::item("Clear Log", "vault.clearLog"), MenuEntry::Separator, MenuEntry::item("Refresh", "vault.refresh")]);
    out
}

/// A key of a selectable row (template, project, environment).
pub fn is_row_key(k: &str) -> bool {
    k.starts_with("t:") || k.starts_with("p:") || k.starts_with("i:")
}

/// Once per paint, before the view builds its rows: starts the service on first sight,
/// mirrors the view's selection, builds or reuses the tree. Returns the row count.
/// `room`: a banner row's text room, in unzoomed pixels.
pub fn prepare(wb: &mut Workbench, selected: Option<&str>, room: f32) -> usize {
    // A guest window has no Vault of its own, and a window with Vault off (or Agents off, which
    // Vault needs) shows no section: nothing starts, nothing is listed.
    if super::unlock::guest(wb) || !wb.features.on(crate::features::Feature::Vault) {
        super::st(wb).tree.painted.clear();
        return 0;
    }
    if !super::st(wb).started {
        super::ensure_started(wb);
    }
    let key = selected.filter(|k| is_row_key(k)).map(str::to_string);
    if super::st(wb).tree.selected != key {
        super::st(wb).tree.selected = key.clone();
        super::log::selection_changed(wb, key.as_deref());
    }
    super::st(wb).tree.painted.clear();
    let Some(snap) = super::st(wb).snap.clone() else { return 0 };
    let chars = super::unlock::banner_chars(room);
    let card = key.as_deref().map(|k| super::card::rows(wb, k, chars)).unwrap_or_default();
    let extra = Extra { banner: super::unlock::banner(wb, room), progress: super::testing::progress_row(wb), details: key.as_deref().map(|k| details(wb, k)).unwrap_or_default(), card, chars };
    let filter = Filter::parse(&wb.agent.custom.vault.filter);
    let folder = super::folder_key(wb);
    let now_secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let input = TreeInput { snap: &snap, filter: &filter, folder: folder.as_deref(), now_secs, extra: &extra };
    super::st(wb).tree.rows(&input).len()
}

/// The view's selection request (a command asked for a row), taken once.
pub fn take_select_request(wb: &mut Workbench) -> Option<String> {
    super::st(wb).tree.select_request.take()
}

/// A template's details while Claude Code's attachment is off in the whole run: only a scripted
/// run of a release build, because the attachment is verified.
pub const NOT_ATTACHED_IN_RUN: &str = "Agents cannot use keys in this test run.";
/// A template's details while Claude Code's safe launch is off.
pub const NEEDS_SAFE_LAUNCH: &str = "Agents can use keys only with Claude Code's safe launch (setting: Claude Code project settings off).";

/// A template's details while the folder loads the project's Claude settings ("Load this
/// project's skills"): the local address is closed there.
pub const PROJECT_SETTINGS_DETAILS: &str = "Off while this folder loads the project's Claude settings. A project file could let commands run without asking.";
/// Codex's details while the folder has its own Codex configuration: Codex's local address is
/// closed there.
pub const CODEX_CONFIG_DETAILS: &str = "Off while this folder has its own Codex setup. It could start programs that get the address.";

/// A template's details in an Agent Mode window while Vault in Agent Mode is off: its switch is not for agents there until the user allows it.
pub const IN_AGENT_MODE: &str = "Agent Mode chats cannot use keys. To allow it, turn on Vault in Agent Mode above.";
/// What the sentences about the local address say of the keys it reaches.
pub const ONE_ENVIRONMENT_KEYS: &str = " (keys with one environment only)";
/// How agents reach a connection in this window: both doors.
pub const BOTH_DOORS: &str = "Claude Code uses it through Ferrum. Its commands can use FERRUM_VAULT_URL (keys with one environment only).";
/// Only the local address.
pub const LOCAL_ONLY: &str = "Claude Code's commands can use FERRUM_VAULT_URL (keys with one environment only).";
/// Codex's commands through the local address: its own sentence,
/// beside Claude Code's, in a local window where Codex goes through Ferrum's bridge.
pub const CODEX_LOCAL: &str = "Codex's commands can use FERRUM_VAULT_URL (keys with one environment only).";
/// Only Claude Code's tools, in a remote window whose server is older than the relay (it replaced `HUB_ONLY_REMOTE`, "... cannot use the local address yet.").
pub const HUB_ONLY_OLD_SERVER: &str = "Claude Code uses it through Ferrum. Agents' commands here cannot use FERRUM_VAULT_URL: reconnect to update the server.";
/// Only Claude Code's tools in a local window (not a state this build reaches: the local door's
/// conditions are the hub's without its attachment rule).
pub const HUB_ONLY: &str = "Claude Code uses it through Ferrum.";
/// Neither door, in a local window: the lines below say why.
pub const NO_DOOR: &str = "Agents cannot use this in this window.";
/// Neither door, in a remote window whose server is older than the relay (it
/// replaced `REMOTE_NO_DOOR`, "Agents in a remote window cannot use keys yet.").
pub const OLD_SERVER: &str = "Agents in this remote window cannot use keys: reconnect to update the server.";

/// [`NOT_ATTACHED_IN_RUN`] only when the hub is off for the run AND the local address is
/// closed: with the address open, [`agents_reach`]'s sentence wins. Pure.
pub fn run_line(attached: bool, local: bool) -> Option<&'static str> {
    (!attached && !local).then_some(NOT_ATTACHED_IN_RUN)
}

/// The details lines about how agents reach a connection, one sentence for each agent that has
/// a door: `hub` (the `ferrum` tools may be attached in this window), `local` (the local address
/// is open in it), `old_server` (the local address is closed only because this remote window's
/// server cannot relay it), `claude` / `codex` (that agent goes through Ferrum's own bridge here,
/// so the open local address is its: Codex in a local window only).
/// A remote window whose server relays has the same sentences as a local one. Pure.
pub fn agents_reach(hub: bool, local: bool, old_server: bool, claude: bool, codex: bool) -> Vec<&'static str> {
    let mut out = Vec::new();
    match (hub, local && claude) {
        (true, true) => out.push(BOTH_DOORS),
        (false, true) => out.push(LOCAL_ONLY),
        (true, false) if old_server => out.push(HUB_ONLY_OLD_SERVER),
        (true, false) => out.push(HUB_ONLY),
        (false, false) => {}
    }
    if local && codex {
        out.push(CODEX_LOCAL);
    }
    if out.is_empty() {
        out.push(if old_server { OLD_SERVER } else { NO_DOOR });
    }
    out
}

/// A template's details while it has no instance: where the key goes (form fix: after the
/// first Save nothing said so).
pub const NO_INSTANCE_YET: &str = "No key yet. Press + on this row to add one.";
/// A template's details in a scratch folder (a chat without a project), and its switch's reason.
pub const IN_SCRATCH_DETAILS: &str = "Chats without a project cannot use keys.";

/// The lines under the selected row: names, lengths, dates and rules; never a value (nor
/// anything of `Instance.extra`, which is not the model's to show).
pub fn details(wb: &Workbench, key: &str) -> Vec<String> {
    let Some(snap) = wb.agent.custom.vault.snap.as_deref() else { return Vec::new() };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut out = if let Some(name) = key.strip_prefix("t:") {
        // a single connection's details are its expanded rows (tree.rs): only the lines about
        // this window are here
        let single = snap.connections.template(name).is_some_and(ferrum_vault::model::is_single);
        let mut d = if single { Vec::new() } else { template_details(snap, name) };
        // a key with one environment: its card says it
        if !single {
            d.extend(reads_lines(snap, super::folder_key(wb).as_deref(), name));
        }
        let state = super::actions::switch_state(wb);
        // with a folder open the card gives the reason
        if state != super::actions::SwitchState::Enabled && super::folder_key(wb).is_none() {
            d.push(state.reason().to_string());
        }
        if super::actions::off_until_close(wb, name) {
            d.push(super::actions::off_text_now(wb).to_string());
        }
        // how agents reach it in this window, in words true for the build and the window
        let local_why = super::hub::why_not(wb, super::hub::Door::Local);
        let (hub, local) = (super::hub::why_not(wb, super::hub::Door::Sdk).is_none(), local_why.is_none());
        let (claude, codex) = super::hub::local_agents(wb);
        // Codex's own rule: its address is closed while the folder
        // has its own Codex configuration, whatever Claude Code's door does
        let codex_config = codex && local && super::hub::codex_config_closed(wb, super::hub::CODEX_ID);
        d.extend(agents_reach(hub, local, local_why == Some(super::hub::OLD_SERVER), claude, codex && !codex_config).into_iter().map(str::to_string));
        if local_why == Some(super::hub::PROJECT_SETTINGS) {
            d.push(PROJECT_SETTINGS_DETAILS.to_string());
        }
        if codex_config {
            d.push(CODEX_CONFIG_DETAILS.to_string());
        }
        // a key with one environment needs no word about that
        if single {
            d.iter_mut().for_each(|l| *l = l.replace(ONE_ENVIRONMENT_KEYS, ""));
        }
        // what the local address's listener could not serve (counts only)
        d.extend(super::endpoint::view_lines(wb));
        d.extend(super::terminals::view_lines(wb, name));
        // why agents cannot use it in this window (the switch still works); in a scripted run
        // of a release build the local address may still be open, and then its sentence above
        // is the true one
        if let Some(l) = run_line(super::hub::attachment_enabled(wb), local) {
            d.push(l.to_string());
        }
        if !super::hub::safe_launch(wb) {
            d.push(NEEDS_SAFE_LAUNCH.to_string());
        }
        // (a scratch folder says so above: turning the choice on would not change it)
        if crate::agent_mode::is_agent(wb) && state != super::actions::SwitchState::Scratch && !super::hub::agent_mode_allowed(wb) {
            d.push(IN_AGENT_MODE.to_string());
        }
        d
    } else if let Some(rest) = key.strip_prefix("p:") {
        project_details(snap, rest)
    } else if let Some(r) = key.strip_prefix("i:").and_then(|r| Reference::parse(r).ok()) {
        environment_details(snap, &r, now)
    } else {
        return Vec::new();
    };
    // what the row's last action did ("Restored the previous keys of 3 instances.") first
    if let Some(n) = super::instances::note(wb, key) {
        out.insert(0, n);
    }
    out.extend(super::log::tail(wb, key));
    out
}

/// `Basic (public_key, secret_key)`.
fn auth_line(t: &Template) -> String {
    let scheme = match &t.auth {
        Auth::Bearer { .. } => "Bearer",
        Auth::Basic { .. } => "Basic",
        Auth::Header { .. } => "Header",
        Auth::Query { .. } => "Query parameter",
        Auth::None => return "Auth: None".into(),
    };
    format!("Auth: {scheme} ({})", t.auth_fields().join(", "))
}

#[cfg(test)]
mod budget_tests {
    #[test]
    fn the_limits_line_shows_the_budget_and_its_count() {
        let mut l = ferrum_vault::model::Limits::default();
        assert_eq!(super::limits_line(&l, None), "Limits: 5 per second \u{b7} 4 at a time \u{b7} 30 s timeout");
        l.per_day = Some(500);
        assert!(super::limits_line(&l, Some(312)).ends_with("\u{b7} 312 of 500 calls in the last 24 hours"));
        assert!(super::limits_line(&l, None).ends_with("0 of 500 calls in the last 24 hours"));
    }
}

/// "Limits: 5 per second · 4 at a time · 30 s timeout · 312 of 500 calls in the last 24 hours".
pub fn limits_line(l: &ferrum_vault::model::Limits, used: Option<u32>) -> String {
    let mut s = format!("Limits: {} per second \u{b7} {} at a time \u{b7} {} s timeout", l.per_second, l.concurrent, l.timeout_secs);
    if let Some(n) = l.per_day {
        s.push_str(&format!(" \u{b7} {} of {n} calls in the last 24 hours", used.unwrap_or(0)));
    }
    s
}

fn template_details(snap: &Snapshot, name: &str) -> Vec<String> {
    let Some(t) = snap.connections.template(name) else { return Vec::new() };
    let envs: Vec<String> = t.environments.iter().map(|e| if e.protected { format!("{} (protected)", e.name) } else { e.name.clone() }).collect();
    let l = &t.limits;
    let mut out = vec![
        format!("Base URL: {}", t.base_url),
        auth_line(t),
        format!("Environments: {}", envs.join(", ")),
        limits_line(l, snap.budget_used.get(name).copied()),
        match &t.test {
            Some(r) => format!("Test request: {} {} (expects {})", r.method, r.path, r.expect),
            None => "No test request".into(),
        },
    ];
    if let Some(first) = t.notes.lines().map(str::trim).find(|l| !l.is_empty()) {
        out.push(format!("Notes: {first}"));
    }
    if snap.connections.instances_of(name).next().is_none() {
        out.push(NO_INSTANCE_YET.to_string());
    }
    out
}

/// Which reads of template `name` run without a card in `folder` where it is on, each line saying which of the two rules it is: an environment's own `reads: allow`
/// (every instance, those added later too), or a reads grant given on a card in this folder, which
/// covers the instances it was given for ("Reads of tst allowed without asking: 12 of 14 instances
/// (2 added later ask first)", counted over the instances the view lists; the list is the sealed
/// copy's, `Snapshot.covered`).
fn reads_lines(snap: &Snapshot, folder: Option<&str>, name: &str) -> Vec<String> {
    let (Some(t), Some(folder)) = (snap.connections.template(name), folder) else { return Vec::new() };
    if !snap.folders.is_on(folder, name) {
        return Vec::new();
    }
    let mut out: Vec<String> = t
        .environments
        .iter()
        .filter(|e| e.reads == Reads::Allow && !e.protected)
        .map(|e| format!("Agents can read {} without asking, {} added later too.", e.name, if t.has_projects { "projects" } else { "keys" }))
        .collect();
    let plural = |n: usize, one: &str, many: &str| if n == 1 { one.to_string() } else { many.to_string() };
    for (pattern, refs) in snap.covered.get(folder).into_iter().flatten() {
        if pattern.split('/').next() != Some(name) {
            continue;
        }
        // the grant's own matching rule (`Folders::read_grant`)
        let mut one = Folders::default();
        one.0.insert(String::new(), FolderState { reads: [(pattern.clone(), Reads::Allow)].into(), ..Default::default() });
        let matching: Vec<String> = snap.connections.instances_of(name).map(Instance::reference).filter(|r| one.read_grant("", r) == Some(Reads::Allow)).map(|r| r.to_string()).collect();
        let covered = matching.iter().filter(|r| refs.contains(*r)).count();
        let later = matching.len() - covered;
        let env = pattern.rsplit('/').next().unwrap_or_default();
        let mut line = format!("Agents can read {env} without asking: {covered} of {} {}.", matching.len(), plural(matching.len(), "key", "keys"));
        if later > 0 {
            line.push_str(&format!(" {later} added later {}.", plural(later, "asks first", "ask first")));
        }
        out.push(line);
    }
    out
}

/// `<template>/<project>`: each environment and which of its keys are set.
fn project_details(snap: &Snapshot, key: &str) -> Vec<String> {
    let Some((name, project)) = key.split_once('/') else { return Vec::new() };
    let Some(t) = snap.connections.template(name) else { return Vec::new() };
    let secrets = t.secret_fields();
    t.environments
        .iter()
        .map(|e| {
            let inst = snap.connections.instances_of(name).find(|i| i.project.as_deref() == Some(project) && i.environment == e.name);
            let Some(i) = inst else { return format!("{}: no keys", e.name) };
            let fields: Vec<String> = secrets.iter().map(|f| format!("{f} {}", if i.fields_set.contains_key(*f) { "set" } else { "not set" })).collect();
            if fields.is_empty() { format!("{}: no keys needed", e.name) } else { format!("{}: {}", e.name, fields.join(" \u{b7} ")) }
        })
        .collect()
}

fn environment_details(snap: &Snapshot, r: &Reference, now: u64) -> Vec<String> {
    let Some(t) = snap.connections.template(&r.template) else { return Vec::new() };
    let Some(env) = t.environment(&r.environment) else { return Vec::new() };
    let fresh;
    let inst = match snap.connections.instance(r) {
        Some(i) => i,
        None => {
            fresh = Instance::new(r);
            &fresh
        }
    };
    let mut out = vec![
        match t.effective_base_url(inst) {
            Ok(u) => format!("Base URL: {u}"),
            Err(e) => format!("Base URL: not valid ({e})"),
        },
        auth_line(t),
    ];
    let plain = t.plain_fields();
    for f in t.auth_fields() {
        out.push(if plain.contains(&f) {
            match inst.plain.get(f) {
                Some(v) => format!("{f}: {v}"),
                None => format!("{f}: not set"),
            }
        } else {
            match inst.fields_set.get(f) {
                Some(i) => format!("{f}: set \u{b7} {} characters \u{b7} changed {}", i.len, i.changed),
                None => format!("{f}: not set"),
            }
        });
    }
    for v in &t.vars {
        out.push(match inst.vars.get(v) {
            Some(x) => format!("{v}: {x} (not secret)"),
            None => format!("{v}: not set"),
        });
    }
    out.push(format!("Reads: {}", if env.reads == Reads::Allow { "without asking" } else { "ask first" }));
    if env.protected {
        out.push("Protected environment".into());
    }
    out.push(format!("Methods: {}", t.methods.join(", ")));
    out.push(match &inst.last_test {
        Some(l) => {
            let mut parts: Vec<String> = Vec::new();
            match (l.status, &l.error) {
                (Some(s), _) => parts.push(s.to_string()),
                (None, Some(e)) => parts.push(e.clone()),
                (None, None) => parts.push(if l.ok { "passed" } else { "failed" }.into()),
            }
            if let Some(ms) = l.ms.filter(|_| l.status.is_some()) {
                parts.push(format!("{ms} ms"));
            }
            let ago = super::tree::ago(now, &l.at);
            if !ago.is_empty() {
                parts.push(ago);
            }
            format!("Last test: {}", parts.join(" \u{b7} "))
        }
        None => "Not tested".into(),
    });
    if snap.previous.contains(&r.to_string()) {
        out.push("Previous keys are kept".into());
    }
    out
}

/// A row's inline actions, left to right: (action, command, tooltip). The template's ON /
/// OFF switch sits before its More (it is not an action of this list).
pub fn row_actions(kind: CKind) -> &'static [(CAct, &'static str, &'static str)] {
    match kind {
        CKind::Template => &[
            (CAct::AddInstance, "vault.addInstance", "Add Instance..."),
            (CAct::ImportKeys, "vault.importKeys", "Import Keys..."),
            (CAct::Test, "vault.test", "Test All"),
            (CAct::More, "", "More Actions..."),
        ],
        CKind::Key => &[
            (CAct::ChangeKey, "vault.changeKey", "Change key..."),
            (CAct::Test, "vault.test", "Test"),
            (CAct::More, "", "More Actions..."),
        ],
        CKind::Project => &[(CAct::Test, "vault.test", "Test"), (CAct::ReplaceKeys, "vault.replaceKeys", "Replace Keys..."), (CAct::More, "", "More Actions...")],
        CKind::Environment => &[
            (CAct::Test, "vault.test", "Test"),
            (CAct::ReplaceKeys, "vault.replaceKeys", "Replace Keys..."),
            (CAct::ShowLog, "vault.showLog", "Show Log"),
            (CAct::More, "", "More Actions..."),
        ],
        _ => &[],
    }
}

/// The label of an inline action or a header action on a row of `kind`.
fn tooltip_of(kind: Option<CKind>, h: &CHit) -> Option<&'static str> {
    match h {
        CHit::Act(_, a) => row_actions(kind?).iter().find(|(x, _, _)| x == a).map(|(_, _, t)| *t),
        CHit::HeaderAct(cmd) => Some(match *cmd {
            "vault.addKey" => "Add key",
            // (the + is the full form, so it says what is different)
            "vault.addTemplate" => "Add a template with projects and environments...",
            "vault.refresh" => "Refresh",
            _ => "More Actions...",
        }),
        _ => None,
    }
}

/// The vault is locked: the folder switches are drawn dimmed (their values are kept; a click
/// still works as before: off at once, on after the unlock).
pub fn vault_locked(wb: &Workbench) -> bool {
    wb.agent.custom.vault.snap.as_deref().is_some_and(|s| matches!(s.vault, ferrum_vault::service::VaultState::Locked))
}

/// The tooltip of a hit of the section (inline actions, the switch).
pub fn tooltip(wb: &Workbench, h: &CHit) -> Option<String> {
    match h {
        CHit::Act(k, _) => {
            let kind = wb.agent.custom.vault.tree.cached().iter().find(|r| &r.key == k)?.kind;
            tooltip_of(Some(kind), h).map(str::to_string)
        }
        CHit::Switch(k) => {
            let on = wb.agent.custom.vault.tree.cached().iter().find(|r| &r.key == k)?.on?;
            let state = super::actions::switch_state(wb);
            if state != super::actions::SwitchState::Enabled {
                return Some(state.reason().into());
            }
            if vault_locked(wb) {
                return Some(super::protect::LOCKED_SWITCH_TIP.into());
            }
            Some(if on { "On for this folder" } else { "Off for this folder" }.into())
        }
        CHit::HeaderAct(_) => tooltip_of(None, h).map(str::to_string),
        CHit::NewTerminal => Some("New Terminal with Vault: programs in it can read with the keys you allow. They never see them".into()),
        CHit::AgentModeSwitch => Some(if super::hub::agent_mode_allowed(wb) { "On for Agent Mode chats" } else { "Off for Agent Mode chats" }.into()),
        _ => None,
    }
}

/// The context menu's entries of a row kind: (label, command). `previous`: the row has
/// previous keys to restore or forget; `on`: the template is on for this folder. Every
/// inline action of the row (and the template's switch) is here too: nothing needs the
/// mouse.
pub fn menu_items(kind: CKind, previous: bool, on: bool) -> Vec<(&'static str, &'static str)> {
    // a single connection: its own few entries
    if kind == CKind::Key {
        let mut v = vec![("Change key...", "vault.changeKey"), ("Test", "vault.test"), ("Advanced...", "vault.edit"), ("Path Rules...", "vault.pathRules"), ("", ""), ("Rename...", "vault.rename")];
        v.push((if on { "Turn Off for This Folder" } else { "Turn On for This Folder..." }, "vault.turnOnForFolder"));
        v.push(("Allow in Vault Terminals...", "vault.allowInTerminals"));
        v.push(("Use in Dev Server...", "vault.useInDevServer"));
        v.push(("", ""));
        if previous {
            v.push(("Restore Previous Keys", "vault.restorePrevious"));
            v.push(("Forget Previous Keys", "vault.forgetPrevious"));
        }
        v.push(("Show Log", "vault.showLog"));
        v.push(("Clear Log", "vault.clearLog"));
        v.push(("", ""));
        v.push(("Remove...", "vault.removeKey"));
        return v;
    }
    let (template, project, env) = (kind == CKind::Template, kind == CKind::Project, kind == CKind::Environment);
    if !(template || project || env) {
        return Vec::new();
    }
    let mut v = Vec::new();
    if template {
        v.push(("Add Instance...", "vault.addInstance"));
        v.push(("Import Keys...", "vault.importKeys"));
        v.push(("", ""));
    }
    v.push(("Edit...", "vault.edit"));
    if template || project {
        v.push(("Rename...", "vault.rename"));
    }
    if template {
        v.push(("Duplicate Template...", "vault.duplicateTemplate"));
        v.push(("", ""));
        v.push((if on { "Turn Off for This Folder" } else { "Turn On for This Folder..." }, "vault.turnOnForFolder"));
    }
    v.push(("", ""));
    v.push(("Replace Keys...", "vault.replaceKeys"));
    if previous {
        v.push(("Restore Previous Keys", "vault.restorePrevious"));
        v.push(("Forget Previous Keys", "vault.forgetPrevious"));
    }
    v.push(("Remove Keys", "vault.removeKeys"));
    v.push(("Delete", "vault.delete"));
    v.push(("", ""));
    if env {
        v.push(("Copy Reference", "vault.copyReference"));
    }
    if template || env {
        v.push(("Show Log", "vault.showLog"));
        v.push(("Clear Log", "vault.clearLog"));
    }
    if template {
        v.push(("Open API Notes", "vault.openNotes"));
    }
    v.push(("Test", "vault.test"));
    v
}

/// The context menu of a row (empty for a row without one); every entry runs its command
/// with `{"key": <row key>}`.
pub fn context_menu(wb: &Workbench, key: &str) -> Vec<MenuEntry> {
    let Some((kind, on)) = wb.agent.custom.vault.tree.cached().iter().find(|r| r.key == key).map(|r| (r.kind, r.on == Some(true))) else { return Vec::new() };
    let previous = wb.agent.custom.vault.snap.as_deref().is_some_and(|s| super::actions::refs_of(s, key).iter().any(|r| s.previous.contains(&r.to_string())));
    let testable = kind != CKind::Key || key_testable(wb, key);
    let in_terminals = key.strip_prefix("t:").is_some_and(|n| super::terminals::is_on(wb, n) == Some(true));
    // what the entry says is what it does, also when the vault opens in between
    let args = |c: &str| if c == "vault.allowInTerminals" { json!({"key": key, "on": !in_terminals}) } else { json!({"key": key}) };
    menu_items(kind, previous, on)
        .into_iter()
        .map(|(l, c)| if in_terminals && c == "vault.allowInTerminals" { ("Stop in Vault Terminals", c) } else { (l, c) })
        .filter(|(_, c)| testable || *c != "vault.test")
        .map(|(label, cmd)| if cmd.is_empty() { MenuEntry::Separator } else { MenuEntry::with_args(label, cmd, args(cmd)) })
        .collect()
}

/// Has the single connection `key` (`t:<name>`) a test request? Without one Test has nothing to
/// run, so its button is not shown (quick keys have none until a pasted command gives one).
pub fn key_testable(wb: &Workbench, key: &str) -> bool {
    let snap = wb.agent.custom.vault.snap.as_deref();
    key.strip_prefix("t:").and_then(|n| snap.and_then(|s| s.connections.template(n))).is_some_and(|t| t.test.is_some())
}

/// The cached row `i` (of the last [`prepare`]).
pub fn row(wb: &Workbench, i: usize) -> Option<&CRow> {
    wb.agent.custom.vault.tree.cached().get(i)
}

/// Can row `i` be selected (a template, a project or an environment)?
pub fn selectable(wb: &Workbench, i: usize) -> bool {
    row(wb, i).is_some_and(|r| key_kind(r.kind))
}

/// The selection key of row `i` when it is selectable.
pub fn key_of(wb: &Workbench, i: usize) -> Option<String> {
    row(wb, i).filter(|r| key_kind(r.kind)).map(|r| r.key.clone())
}

/// What the dump keeps of a painted row: its rect, its twistie's, its actions' (with their
/// labels), its switch's and a link row's link.
pub fn painted(wb: &Workbench, i: usize, rr: Rect, hits: &[(Rect, CHit)]) -> PaintedRow {
    let kind = row(wb, i).map(|r| r.kind);
    let label = |h: &CHit| tooltip_of(kind, h).unwrap_or("");
    // left to right
    let mut actions: Vec<(&'static str, &'static str, Rect)> = hits
        .iter()
        .filter_map(|(r, h)| match h {
            CHit::HeaderAct(cmd) => Some((*cmd, label(h), *r)),
            CHit::Act(_, CAct::More) => Some(("more", label(h), *r)),
            CHit::Act(_, a) => Some((a.command(), label(h), *r)),
            _ => None,
        })
        .collect();
    actions.sort_by(|a, b| a.2.x.total_cmp(&b.2.x));
    let find = |f: fn(&CHit) -> bool| hits.iter().find(|(_, h)| f(h)).map(|(r, _)| *r);
    PaintedRow { i, rect: rr, twistie: find(|h| matches!(h, CHit::Twistie(_))), actions, switch: find(|h| matches!(h, CHit::Switch(_))), link: find(|h| matches!(h, CHit::Link(..))) }
}

/// A row's accessible name: its label and what its text and count say, e.g.
/// `"catalogs, Catalog services, 50 projects, off for this folder"`.
pub fn accessible_name(r: &CRow, filtered: bool) -> String {
    let mut parts = vec![r.label.clone()];
    if let Some((n, of)) = r.count {
        parts.push(match (r.kind, filtered) {
            (CKind::Project, false) => format!("{n} of {of} environments with keys"),
            _ => format!("{n} of {of} shown"),
        });
    }
    parts.extend(r.text.split(" \u{b7} ").map(|p| p.trim_start_matches("! ")).filter(|p| !p.is_empty()).map(|p| match p {
        // the folder switch, in words that stand alone
        "on" | "off" => format!("{p} for this folder"),
        _ => p.to_string(),
    }));
    parts.join(", ")
}

/// The rows the frame painted (for the dump).
pub fn set_painted(wb: &mut Workbench, rows: Vec<PaintedRow>) {
    super::st(wb).tree.painted = rows;
}

/// An inline action's glyph in `r`.
fn act_glyph(sc: &mut Scene, act: CAct, r: Rect, c: Color) {
    let s = r.w.min(r.h);
    let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let p = |x: f32, y: f32| Point::new(cx + x * s, cy + y * s);
    let lw = (s / 14.0).clamp(1.0, 2.0);
    match act {
        CAct::AddInstance => icons::draw(sc, Icon::Add, r, c),
        CAct::ImportKeys => {
            // an arrow down into a tray
            sc.line(p(0.0, -0.4), p(0.0, 0.12), lw, c);
            sc.line(p(-0.18, -0.06), p(0.0, 0.12), lw, c);
            sc.line(p(0.18, -0.06), p(0.0, 0.12), lw, c);
            sc.line(p(-0.36, 0.1), p(-0.36, 0.36), lw, c);
            sc.line(p(-0.36, 0.36), p(0.36, 0.36), lw, c);
            sc.line(p(0.36, 0.36), p(0.36, 0.1), lw, c);
        }
        CAct::Test => {
            // play
            sc.line(p(-0.2, -0.3), p(-0.2, 0.3), lw, c);
            sc.line(p(-0.2, -0.3), p(0.3, 0.0), lw, c);
            sc.line(p(-0.2, 0.3), p(0.3, 0.0), lw, c);
        }
        CAct::ReplaceKeys => {
            // a key: a ring and a bit
            let d = s * 0.32;
            let o = p(-0.2, 0.0);
            sc.border(Rect::new(o.x - d * 0.5, o.y - d * 0.5, d, d), lw, d * 0.5, c);
            sc.line(p(-0.04, 0.0), p(0.38, 0.0), lw, c);
            sc.line(p(0.24, 0.0), p(0.24, 0.16), lw, c);
            sc.line(p(0.36, 0.0), p(0.36, 0.14), lw, c);
        }
        CAct::ChangeKey => act_glyph(sc, CAct::ReplaceKeys, r, c),
        CAct::ShowLog => {
            // lines of text
            for y in [-0.26, -0.08, 0.1, 0.28] {
                sc.line(p(-0.32, y), p(if y > 0.2 { 0.1 } else { 0.32 }, y), lw, c);
            }
        }
        CAct::More => icons::draw(sc, Icon::Ellipsis, r, c),
    }
}

/// Ellipsized text drawn inside `max_w` (clipped there too); returns its width.
#[allow(clippy::too_many_arguments)]
fn fit(scene: &mut Scene, cx: &mut Cx, text: &str, font: FontId, size: f32, col: Color, at: Point, max_w: f32, h: f32) -> f32 {
    if max_w <= 0.0 || text.is_empty() {
        return 0.0;
    }
    let l = view_kit::ellipsize(cx, text, font, size, max_w, col);
    scene.push_clip(Rect::new(at.x, at.y, max_w, h));
    scene.draw_text_line(&l, at, h);
    scene.pop_clip();
    l.width().min(max_w)
}

/// The state mark in the 16 px box `b`: ✓ tested, ✕ failed, ● protected, `!` no keys.
fn mark(scene: &mut Scene, cx: &mut Cx, wb: &Workbench, b: Rect, st: CState) {
    let (th, m) = (&wb.theme, &wb.m);
    let p = |x: f32, y: f32| Point::new(b.x + x * b.w, b.y + y * b.h);
    let lw = m.px(1.5);
    match st {
        CState::None => {}
        CState::Ok => {
            scene.line(p(0.2, 0.55), p(0.42, 0.75), lw, th.state_success);
            scene.line(p(0.42, 0.75), p(0.8, 0.28), lw, th.state_success);
        }
        CState::Failed => {
            scene.line(p(0.25, 0.25), p(0.75, 0.75), lw, th.error_fg);
            scene.line(p(0.75, 0.25), p(0.25, 0.75), lw, th.error_fg);
        }
        CState::Protected => {
            let d = m.px(6.0);
            scene.fill_rounded(Rect::new(b.x + (b.w - d) * 0.5, b.y + (b.h - d) * 0.5, d, d), d * 0.5, th.state_warning);
        }
        CState::NoKeys => {
            let l = cx.text().shape("!", crate::workbench::UI_SEMIBOLD, m.ui, th.state_warning);
            scene.draw_text_line(&l, Point::new(b.x + (b.w - l.width()) * 0.5, b.y), b.h);
        }
        CState::Locked => icons::draw(scene, Icon::Lock, b, th.sidebar_fg),
    }
}

/// The count at the right edge `right` of a row: a badge for "all of them", else "2 of 3".
/// Returns its width.
#[allow(clippy::too_many_arguments)]
fn count(scene: &mut Scene, cx: &mut Cx, wb: &Workbench, (n, of): (u32, u32), right: f32, yy: f32, row_h: f32, as_text: bool) -> f32 {
    let (th, m) = (&wb.theme, &wb.m);
    if n == of && !as_text {
        return if of > 0 { view_kit::paint_badge(scene, cx, th, m, right, yy + row_h * 0.5, of as usize) } else { 0.0 };
    }
    let l = cx.text().shape(&format!("{n} of {of}"), FontId::UI, m.ui_small, th.desc_fg);
    scene.draw_text_line(&l, Point::new(right - l.width(), yy), row_h);
    l.width()
}

/// The width the view's action buttons take at the right of the filter row.
pub fn actions_width(m: &crate::workbench::Metrics) -> f32 {
    m.px(22.0) * HEADER_ACTS.len() as f32 + m.px(4.0)
}

/// Paint the view's action buttons (Add, Refresh, More) at the right end of `row`, a 20 px button in
/// a 22 px target each; returns their hits and keeps their rects for the dump.
pub fn paint_actions(wb: &mut Workbench, scene: &mut Scene, _cx: &mut Cx, row: Rect, hover: Option<&CHit>) -> Vec<(Rect, CHit)> {
    let (m, th) = (wb.m, wb.theme.clone());
    let (hit_w, btn) = (m.px(22.0), m.px(20.0));
    let mut right = row.right();
    let mut hits = Vec::new();
    let mut acts = Vec::new();
    for (icon, cmd) in HEADER_ACTS.iter().rev() {
        let label = tooltip_of(None, &CHit::HeaderAct(cmd)).unwrap_or("");
        let hovered = hover == Some(&CHit::HeaderAct(cmd));
        let hb = Rect::new(right - hit_w, row.y + (row.h - hit_w) * 0.5, hit_w, hit_w);
        let b = Rect::new(hb.x + (hit_w - btn) * 0.5, hb.y + (hit_w - btn) * 0.5, btn, btn);
        // (Add key is the key glyph with its tooltip: the filter box keeps its width)
        view_kit::icon_button(scene, &th, b, hovered, |sc, r, c| match icon {
            Some(i) => icons::draw(sc, *i, r, c),
            None => act_glyph(sc, CAct::ReplaceKeys, r, c),
        });
        acts.push((*cmd, label, hb));
        hits.push((hb, CHit::HeaderAct(cmd)));
        right -= hit_w;
    }
    acts.reverse();
    super::st(wb).tree.painted_acts = acts;
    hits
}

/// The label of the view's terminal button.
pub const NEW_TERMINAL_LABEL: &str = "New Vault Terminal";

/// Paint the "New Vault Terminal" button in `r`. None in an Agent Mode window, which has no
/// terminal panel, and none while a form is open: the form gets the view's height.
pub fn paint_terminal_button(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, hover: Option<&CHit>) -> Option<(Rect, CHit)> {
    let form = super::quick::is_open(wb) || wb.agent.custom.vault.form.is_some();
    let shown = !form && wb.commands.exists(super::terminals::NEW_COMMAND) && !crate::agent_mode::is_agent(wb);
    super::st(wb).terminal_button = shown.then_some(r);
    if !shown {
        return None;
    }
    let (m, th) = (wb.m, wb.theme.clone());
    view_kit::paint_secondary_button(scene, cx, &th, &m, r, NEW_TERMINAL_LABEL, hover == Some(&CHit::NewTerminal));
    Some((r, CHit::NewTerminal))
}

/// Paint row `i` in `rr`; returns its hit rectangles (later ones win).
#[allow(clippy::too_many_arguments)]
pub fn paint_row(wb: &Workbench, scene: &mut Scene, cx: &mut Cx, i: usize, rr: Rect, hover: Option<&CHit>, selected: bool, focused: bool) -> Vec<(Rect, CHit)> {
    let mut hits = Vec::new();
    let Some(r) = row(wb, i) else { return hits };
    let (m, th) = (wb.m, &wb.theme);
    let (yy, row_h) = (rr.y, rr.h);
    let isz = m.px(16.0);
    let x0 = rr.x + m.px(4.0) + r.indent as f32 * m.px(16.0);
    // the label column: after the twistie and the state mark
    let lx = x0 + isz * 2.0 + m.px(4.0);
    match r.kind {
        CKind::CardTitle | CKind::CardText | CKind::Choice => paint_card_row(wb, scene, cx, r, rr, hover, &mut hits),
        CKind::Empty => {
            fit(scene, cx, &r.label, FontId::UI, m.ui_small, th.desc_fg, Point::new(rr.x + m.px(28.0), yy), rr.right() - rr.x - m.px(32.0), row_h);
        }
        CKind::Banner | CKind::Status | CKind::Progress | CKind::Detail | CKind::Link => {
            let col = match r.kind {
                CKind::Banner => th.state_warning,
                CKind::Link => th.link_fg,
                // the status row: the list's own text colour (a status, not a warning)
                CKind::Status => th.sidebar_fg,
                _ => th.desc_fg,
            };
            let text = match &r.part {
                Some(p) => p.clone(),
                None if r.label.is_empty() => r.text.clone(),
                None if r.text.is_empty() => r.label.clone(),
                None => format!("{} \u{00b7} {}", r.label, r.text),
            };
            // (a detail under an environment keeps its indent; a key's own starts with the banners)
            let x = rr.x + m.px(28.0) + if r.kind == CKind::Detail { r.indent.saturating_sub(1) as f32 * m.px(16.0) } else { 0.0 };
            // the locked Protection row: the lock glyph in the gutter before its text
            if r.state == CState::Locked {
                mark(scene, cx, wb, Rect::new(x - isz - m.px(4.0), yy + (row_h - isz) * 0.5, isz, isz), r.state);
            }
            let w = fit(scene, cx, &text, FontId::UI, m.ui_small, col, Point::new(x, yy), rr.right() - x - m.px(4.0), row_h);
            if let Some((cmd, args)) = &r.command {
                let hit = CHit::Link(cmd, args.clone());
                if hover == Some(&hit) {
                    scene.fill_rect(Rect::new(x, yy + row_h - m.px(4.0), w, 1.0), col);
                }
                hits.push((Rect::new(x - m.px(2.0), yy, w + m.px(4.0), row_h), hit));
            }
        }
        CKind::Template | CKind::Key | CKind::Project | CKind::Environment => {
            let key = &r.key;
            let hovered = matches!(hover, Some(CHit::Row(k) | CHit::Twistie(k) | CHit::Act(k, _) | CHit::Switch(k)) if k == key);
            if selected {
                scene.fill_rect(rr, if focused { th.list_active_bg } else { th.list_inactive_bg });
                // the list's focus ring, inside the row, while the view has the keyboard
                if focused {
                    scene.stroke_rect(rr, m.px(1.0).max(1.0), th.list_focus_outline);
                }
            } else if hovered {
                scene.fill_rect(rr, th.list_hover_bg);
            }
            hits.push((rr, CHit::Row(key.clone())));
            if let Some(open) = r.expanded {
                let b = Rect::new(x0, yy + (row_h - isz) * 0.5, isz, isz);
                icons::draw(scene, if open { Icon::ChevronDown } else { Icon::ChevronRight }, b, th.icon_fg);
                hits.push((Rect::new(x0, yy, isz, row_h), CHit::Twistie(key.clone())));
            }
            mark(scene, cx, wb, Rect::new(x0 + isz, yy + (row_h - isz) * 0.5, isz, isz), r.state);
            let mut right = rr.right() - m.px(8.0);
            let enabled = super::actions::switch_state(wb) == super::actions::SwitchState::Enabled;
            if hovered || selected {
                // right to left: More, the template's switch, then the others
                let (hit_w, icon_w) = (m.px(22.0), m.px(20.0));
                // (a single connection without a test request has no Test button)
                let testable = r.kind != CKind::Key || key_testable(wb, key);
                for (act, _, _) in row_actions(r.kind).iter().rev().filter(|(a, _, _)| testable || *a != CAct::Test) {
                    let hb = Rect::new(right - hit_w, yy + (row_h - hit_w) * 0.5, hit_w, hit_w);
                    let b = Rect::new(hb.x + (hit_w - icon_w) * 0.5, hb.y + (hit_w - icon_w) * 0.5, icon_w, icon_w);
                    let hit = CHit::Act(key.clone(), *act);
                    view_kit::icon_button(scene, th, b, hover == Some(&hit), |sc, rc, c| act_glyph(sc, *act, rc, c));
                    hits.push((hb, hit));
                    right -= hit_w + m.px(2.0);
                    if *act == CAct::More
                        && let Some(on) = r.on
                    {
                        let sw = Rect::new(right - m.px(32.0), yy + (row_h - m.px(18.0)) * 0.5, m.px(32.0), m.px(18.0));
                        // while the vault is locked the switch is drawn dimmed: its value is kept, nothing uses it
                        view_kit::paint_switch_enabled(scene, th, &m, sw, on, enabled && !vault_locked(wb));
                        hits.push((sw.inset(-m.px(2.0)), CHit::Switch(key.clone())));
                        right = sw.x - m.px(4.0);
                    }
                }
                right -= m.px(4.0);
            }
            if let Some(c) = r.count {
                right -= count(scene, cx, wb, c, right, yy, row_h, false) + m.px(8.0);
            }
            let fg = if selected && focused { th.list_active_fg } else { th.sidebar_fg };
            let lw = fit(scene, cx, &r.label, FontId::UI, m.ui, fg, Point::new(lx, yy), right - lx, row_h);
            let tx = lx + lw + m.px(8.0);
            // with the action buttons shown the hint gets what is left: whole or not at all
            // (a "t..." says nothing)
            let room = right - tx;
            // (shaped only while the buttons are shown: that is the only time it matters)
            let buttons = hovered || selected;
            let whole = buttons && !r.text.is_empty() && cx.text().shape(&r.text, FontId::UI, m.ui_small, th.desc_fg).width() <= room;
            if whole || !buttons {
                fit(scene, cx, &r.text, FontId::UI, m.ui_small, th.desc_fg, Point::new(tx, yy), room, row_h);
            }
        }
    }
    hits
}

/// A row of the selected key's card: a line down its left, then the question, a sentence, or a
/// switch with its name (a word in the switch's place where it is neither on nor off).
fn paint_card_row(wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: &CRow, rr: Rect, hover: Option<&CHit>, hits: &mut Vec<(Rect, CHit)>) {
    let (m, th) = (wb.m, &wb.theme);
    scene.fill_rect(Rect::new(rr.x + m.px(18.0), rr.y, m.px(2.0), rr.h), th.input_border);
    let x = rr.x + m.px(28.0);
    let right = rr.right() - m.px(8.0);
    if r.kind != CKind::Choice {
        let (font, size, col) = if r.kind == CKind::CardTitle { (crate::workbench::UI_SEMIBOLD, m.ui_small, th.sidebar_fg) } else { (FontId::UI, m.ui_small, th.desc_fg) };
        fit(scene, cx, r.part.as_deref().unwrap_or(&r.text), font, size, col, Point::new(x, rr.y), rr.right() - x - m.px(4.0), rr.h);
        return;
    }
    let choice = r.command.as_ref().and_then(|(_, a)| super::card::Choice::of(a.get("choice")?.as_str()?));
    let name = r.command.as_ref().and_then(|(_, a)| a.get("template")?.as_str());
    let (Some(choice), Some(name)) = (choice, name) else { return };
    let enabled = r.state != CState::Locked;
    let target = match r.on {
        Some(on) => {
            let sw = Rect::new(right - m.px(32.0), rr.y + (rr.h - m.px(18.0)) * 0.5, m.px(32.0), m.px(18.0));
            view_kit::paint_switch_enabled(scene, th, &m, sw, on, enabled && !vault_locked(wb));
            sw.inset(-m.px(2.0))
        }
        None => {
            let l = cx.text().shape(&r.text, FontId::UI, m.ui_small, th.desc_fg);
            let at = Rect::new(right - l.width(), rr.y, l.width(), rr.h);
            scene.draw_text_line(&l, Point::new(at.x, rr.y), rr.h);
            at
        }
    };
    let hit = CHit::Choice(name.to_string(), choice);
    if hover == Some(&hit) && enabled {
        scene.stroke_rect(target, m.px(1.0).max(1.0), th.input_border);
    }
    fit(scene, cx, &r.label, FontId::UI, m.ui, th.sidebar_fg, Point::new(x, rr.y), target.x - x - m.px(8.0), rr.h);
    // (a dimmed one answers too: with the reason)
    hits.push((target, hit));
}

/// A left click on a hit of the section (`clicks`: 2 = double click).
pub fn click(wb: &mut Workbench, cx: &mut Cx, h: &CHit, pos: Point, clicks: u32, selected: &mut Option<String>) {
    match h {
        CHit::HeaderAct(cmd) if *cmd == SECTION_MENU => {
            let m = section_menu(wb);
            wb.open_context_menu(pos, m)
        }
        CHit::HeaderAct(cmd) => {
            wb.run_command(cx, cmd, &json!({}));
        }
        CHit::NewTerminal => {
            wb.run_command(cx, super::terminals::NEW_COMMAND, &json!({}));
        }
        CHit::Row(k) => {
            *selected = Some(k.clone());
            if clicks >= 2 {
                toggle(wb, k);
            }
        }
        CHit::Twistie(k) => super::st(wb).tree.toggle(k),
        CHit::Act(k, act) => {
            *selected = Some(k.clone());
            if *act == CAct::More {
                open_menu(wb, pos, k);
            } else {
                wb.run_command(cx, act.command(), &json!({"key": k}));
            }
        }
        // a disabled switch does nothing; its reason is its tooltip and the template's details
        CHit::Switch(k) if super::actions::switch_state(wb) == super::actions::SwitchState::Enabled => {
            super::actions::switch_clicked(wb, cx, &json!({"key": k}));
        }
        CHit::Switch(k) => *selected = Some(k.clone()),
        CHit::Choice(name, choice) => super::card::click(wb, cx, name, *choice),
        CHit::AgentModeRow => *selected = Some(AGENT_MODE_KEY.into()),
        // the one gesture that may turn Vault in Agent Mode on
        CHit::AgentModeSwitch => {
            *selected = Some(AGENT_MODE_KEY.into());
            super::actions::agent_mode_clicked(wb, cx);
        }
        CHit::Link(cmd, args) => {
            wb.run_command(cx, cmd, args);
        }
    }
}

/// The view's selection key of the Vault in Agent Mode row (not a row of the tree).
pub const AGENT_MODE_KEY: &str = "agentMode";
/// The row's name and its line.
pub const AGENT_MODE_LABEL: &str = "Vault in Agent Mode";
pub const AGENT_MODE_LINE: &str = "Agent Mode chats can use the keys that are on for their folder. Trusted project folders only.";

/// Paint the Vault in Agent Mode row at the top of the view in `area` (its width; from its top):
/// the name, the ON / OFF switch at the right (what agents get as this window judges it) and the
/// line under them, wrapped. Returns its height and hits (the row, then its switch).
#[allow(clippy::too_many_arguments)]
pub fn paint_agent_mode_row(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, area: Rect, hover: Option<&CHit>, selected: bool, focused: bool) -> (f32, Vec<(Rect, CHit)>) {
    let (m, th) = (wb.m, wb.theme.clone());
    let (row_h, line_h) = (m.px(22.0), m.px(18.0));
    let (pad, sw_w) = (m.px(8.0), m.px(32.0));
    let text_w = (area.w - pad * 2.0).max(0.0);
    let lines = view_kit::wrap_detail(AGENT_MODE_LINE, text_w, |t| cx.text().shape(t, FontId::UI, m.ui_small, th.desc_fg).width());
    let h = row_h + lines.len() as f32 * line_h + m.px(4.0);
    let rr = Rect::new(area.x, area.y, area.w, h);
    if selected {
        scene.fill_rect(rr, if focused { th.list_active_bg } else { th.list_inactive_bg });
        if focused {
            scene.stroke_rect(rr, m.px(1.0).max(1.0), th.list_focus_outline);
        }
    } else if matches!(hover, Some(CHit::AgentModeRow | CHit::AgentModeSwitch)) {
        scene.fill_rect(rr, th.list_hover_bg);
    }
    let on = super::hub::agent_mode_allowed(wb);
    let sw = Rect::new(area.right() - pad - sw_w, area.y + (row_h - m.px(18.0)) * 0.5, sw_w, m.px(18.0));
    view_kit::paint_switch(scene, &th, &m, sw, on);
    let fg = if selected && focused { th.list_active_fg } else { th.sidebar_fg };
    fit(scene, cx, AGENT_MODE_LABEL, FontId::UI, m.ui, fg, Point::new(area.x + pad, area.y), sw.x - m.px(8.0) - area.x - pad, row_h);
    for (n, l) in lines.iter().enumerate() {
        let y = area.y + row_h + n as f32 * line_h;
        fit(scene, cx, l, FontId::UI, m.ui_small, th.desc_fg, Point::new(area.x + pad, y), text_w, line_h);
    }
    (h, vec![(rr, CHit::AgentModeRow), (sw.inset(-m.px(2.0)), CHit::AgentModeSwitch)])
}

/// A key on the selected Vault in Agent Mode row: Space is its switch (as a click on it).
pub fn agent_mode_key(wb: &mut Workbench, cx: &mut Cx, key: Key, mods: Modifiers) -> bool {
    if key == Key::Space && mods == Modifiers::NONE {
        super::actions::agent_mode_clicked(wb, cx);
        return true;
    }
    false
}

/// Expand or collapse the row `key` when it has children (Enter, a double click).
pub fn toggle(wb: &mut Workbench, key: &str) {
    if super::st(wb).tree.cached().iter().any(|r| r.key == key && r.expanded.is_some()) {
        super::st(wb).tree.toggle(key);
    }
}

/// A key on a selected connections row (Up and Down are the view's: they walk every row of
/// the view, as Home and End do). Returns true when handled; the view then scrolls the
/// selected row into view.
pub fn key(wb: &mut Workbench, cx: &mut Cx, key: Key, mods: Modifiers, selected: &mut Option<String>) -> bool {
    let Some(k) = selected.clone().filter(|k| is_row_key(k)) else { return false };
    let rows = wb.agent.custom.vault.tree.cached();
    let Some(i) = rows.iter().position(|r| r.key == k) else { return false };
    let (kind, indent, has_children) = (rows[i].kind, rows[i].indent, rows[i].expanded.is_some());
    // a filtered tree shows every row open (toggling changes nothing there)
    let filtered = !Filter::parse(&wb.agent.custom.vault.filter).is_empty();
    let open = has_children && (filtered || wb.agent.custom.vault.tree.is_expanded(&k));
    let plain = mods == Modifiers::NONE;
    let args = json!({"key": k});
    match key {
        Key::Right if plain => {
            if has_children && !open {
                super::st(wb).tree.toggle(&k);
            } else if open {
                // the first child (the rows below it, past its detail lines)
                let child = rows[i + 1..].iter().find(|r| !matches!(r.kind, CKind::Detail | CKind::CardTitle | CKind::CardText | CKind::Choice)).filter(|r| r.indent > indent && key_kind(r.kind)).map(|r| r.key.clone());
                if let Some(c) = child {
                    *selected = Some(c);
                }
            }
        }
        Key::Left if plain => {
            if open && !filtered {
                super::st(wb).tree.toggle(&k);
            } else if let Some(p) = wb.agent.custom.vault.tree.parent(&k).filter(|p| rows.iter().any(|r| &r.key == p)) {
                *selected = Some(p);
            }
        }
        Key::Enter if plain => {
            if kind == CKind::Environment {
                wb.run_command(cx, "vault.test", &args);
            } else {
                toggle(wb, &k);
            }
        }
        // the template's folder switch (a disabled one: the command gives the reason)
        Key::Space if plain && matches!(kind, CKind::Template | CKind::Key) => {
            super::actions::switch_clicked(wb, cx, &args);
        }
        Key::F(2) if plain && kind != CKind::Environment => {
            wb.run_command(cx, "vault.rename", &args);
        }
        // a single connection's Delete is Remove (one question, everything of it goes)
        Key::Delete if plain => {
            wb.run_command(cx, if kind == CKind::Key { "vault.removeKey" } else { "vault.delete" }, &args);
        }
        Key::F(10) if mods == Modifiers::SHIFT => open_menu_at_row(wb, i, &k),
        Key::ContextMenu if plain => open_menu_at_row(wb, i, &k),
        Key::Char('c') if kind == CKind::Environment && mods.ctrl && !mods.alt && !mods.shift && !mods.meta => {
            wb.run_command(cx, "vault.copyReference", &args);
        }
        _ => return false,
    }
    true
}

fn key_kind(k: CKind) -> bool {
    matches!(k, CKind::Template | CKind::Key | CKind::Project | CKind::Environment)
}

/// The context menu of row `i` under its label (Shift+F10, the Menu key).
fn open_menu_at_row(wb: &mut Workbench, i: usize, key: &str) {
    let m = wb.m;
    let at = wb.agent.custom.vault.tree.painted.iter().find(|p| p.i == i).map(|p| p.rect);
    let Some(r) = at else { return };
    open_menu(wb, Point::new(r.x + m.px(24.0), r.bottom()), key);
}

/// A right click on a hit of the section: the row's context menu (it selects the row), or
/// the header's menu.
pub fn right_click(wb: &mut Workbench, h: &CHit, pos: Point, selected: &mut Option<String>) {
    match h {
        CHit::HeaderAct(_) => {
            let m = section_menu(wb);
            wb.open_context_menu(pos, m)
        }
        CHit::Row(k) | CHit::Twistie(k) | CHit::Act(k, _) | CHit::Switch(k) => {
            *selected = Some(k.clone());
            open_menu(wb, pos, k);
        }
        CHit::AgentModeRow | CHit::AgentModeSwitch => *selected = Some(AGENT_MODE_KEY.into()),
        CHit::Link(..) | CHit::NewTerminal | CHit::Choice(..) => {}
    }
}

fn open_menu(wb: &mut Workbench, pos: Point, key: &str) {
    let menu = context_menu(wb, key);
    if !menu.is_empty() {
        wb.open_context_menu(pos, menu);
    }
}

/// Register this part's commands: the scripted tests' selection and expansion.
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    let key = |a: &Value| a.get("key").and_then(Value::as_str).map(str::to_string);
    wb.commands.register(
        Cmd::new("vault.test.select", "Test Select Connection", move |wb, _cx, a| {
            if let Some(k) = key(a) {
                super::st(wb).tree.select_request = Some(k);
            }
        })
        .test_only(),
    );
    wb.commands.register(
        Cmd::new("vault.test.toggle", "Test Toggle Connection", move |wb, _cx, a| {
            if let Some(k) = key(a) {
                super::st(wb).tree.toggle(&k);
            }
        })
        .test_only(),
    );
}

/// This part's dump-state: nothing (the rows are dumped with the tree, `/vault/tree`).
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}

#[cfg(test)]
mod tests {
    use super::*;

    /// In a scripted run of a release build (the hub off) the local address may be
    /// open; then the details say only how agents reach it, never that they cannot.
    #[test]
    fn the_run_line_never_contradicts_the_local_address() {
        assert_eq!(run_line(false, false), Some(NOT_ATTACHED_IN_RUN));
        assert_eq!(run_line(false, true), None);
        assert_eq!(run_line(true, true), None);
        assert_eq!(run_line(true, false), None);
    }

    fn labels(kind: CKind, previous: bool) -> Vec<&'static str> {
        menu_items(kind, previous, false).into_iter().filter(|(_, c)| !c.is_empty()).map(|(l, _)| l).collect()
    }

    #[test]
    fn a_keys_menu_opens_its_path_rules() {
        let menu = menu_items(CKind::Key, false, true);
        let at = menu.iter().position(|e| *e == ("Advanced...", "vault.edit")).expect("Advanced...");
        assert_eq!(menu[at + 1], ("Path Rules...", "vault.pathRules"));
    }

    #[test]
    fn previous_keys_add_restore_and_forget() {
        for kind in [CKind::Template, CKind::Project, CKind::Environment] {
            let (without, with) = (labels(kind, false), labels(kind, true));
            assert!(!without.contains(&"Restore Previous Keys") && !without.contains(&"Forget Previous Keys"));
            let at = with.iter().position(|l| *l == "Replace Keys...").unwrap();
            assert_eq!(with[at + 1..at + 3], ["Restore Previous Keys", "Forget Previous Keys"], "{kind:?}");
        }
        assert!(labels(CKind::Detail, true).is_empty());
    }

    #[test]
    fn the_accessible_name_reads_the_row() {
        let row = |kind, label: &str, text: &str, count| CRow { kind, key: String::new(), indent: 0, label: label.into(), text: text.into(), state: CState::None, count, expanded: None, on: None, command: None, part: None };
        assert_eq!(accessible_name(&row(CKind::Template, "catalogs", "Catalog services \u{b7} 50 projects \u{b7} off for this folder", None), false), "catalogs, Catalog services, 50 projects, off for this folder");
        assert_eq!(accessible_name(&row(CKind::Project, "catalog", "! 1 without keys", Some((2, 3))), false), "catalog, 2 of 3 environments with keys, 1 without keys");
        assert_eq!(accessible_name(&row(CKind::Project, "catalog", "", Some((3, 3))), true), "catalog, 3 of 3 shown");
        assert_eq!(accessible_name(&row(CKind::Environment, "prod", "protected \u{b7} not tested", None), false), "prod, protected, not tested");
    }

    /// The template's details say which reads run without a card in this
    /// folder and by which rule: the environment's own (every instance, added later too), or the
    /// reads grant, counted over the instances it was given for.
    #[test]
    fn the_details_say_which_reads_run_without_a_card_and_why() {
        let t: Template = serde_json::from_value(json!({"name": "catalogs", "base_url": "https://api.example/p/{project}/{env}", "has_projects": true, "environments": [{"name": "stage", "reads": "allow"}, {"name": "tst"}, {"name": "prod", "protected": true, "reads": "allow"}], "auth": {"scheme": "none"}})).unwrap();
        let mut c = ferrum_vault::model::Connections::default();
        c.add_template(t).unwrap();
        for p in ["a", "b", "c", "d"] {
            for e in ["stage", "tst"] {
                c.upsert_instance(Instance::new(&Reference::parse(&format!("catalogs/{p}/{e}")).unwrap())).unwrap();
            }
        }
        let mut folders = Folders::default();
        folders.set_on("/w", "catalogs", true);
        folders.set_read_grant("/w", "catalogs/*/tst").unwrap();
        let covered = [("/w".to_string(), [("catalogs/*/tst".to_string(), ["catalogs/a/tst", "catalogs/b/tst"].iter().map(|s| s.to_string()).collect())].into())].into();
        let snap = Snapshot { rev: 1, connections: c, folders, covered, terminals: Default::default(), vault: ferrum_vault::service::VaultState::Open, kind: None, elsewhere: false, form_changed: false, key_leftover: None, recoverable: false, idle_lock_at: None, auto_lock: None, user_key_offered: false, user_key_hardware: None, budget_used: Default::default(), only_counted: false, previous: Default::default(), drift: Vec::new(), agent_mode: None, log_error: None, dir: None, notices: Vec::new() }; // (the new Snapshot members form_changed and key_leftover) (recoverable) (idle_lock_at and auto_lock)
        assert_eq!(reads_lines(&snap, Some("/w"), "catalogs"), ["Agents can read stage without asking, projects added later too.", "Agents can read tst without asking: 2 of 4 keys. 2 added later ask first."]);
        // all covered: no "added later"; another folder, or none: nothing
        let mut all = snap.clone();
        all.covered.get_mut("/w").unwrap().get_mut("catalogs/*/tst").unwrap().extend(["catalogs/c/tst".to_string(), "catalogs/d/tst".to_string()]);
        assert_eq!(reads_lines(&all, Some("/w"), "catalogs")[1], "Agents can read tst without asking: 4 of 4 keys.");
        let mut one = snap.clone();
        one.covered.get_mut("/w").unwrap().get_mut("catalogs/*/tst").unwrap().insert("catalogs/c/tst".to_string());
        assert_eq!(reads_lines(&one, Some("/w"), "catalogs")[1], "Agents can read tst without asking: 3 of 4 keys. 1 added later asks first.");
        assert!(reads_lines(&snap, Some("/v"), "catalogs").is_empty());
        assert!(reads_lines(&snap, None, "catalogs").is_empty());
    }

    #[test]
    fn every_menu_entry_and_action_names_a_vault_command() {
        for kind in [CKind::Template, CKind::Project, CKind::Environment] {
            let menu = menu_items(kind, true, false);
            for (_, c) in menu.iter().filter(|(l, _)| !l.is_empty()) {
                assert!(c.starts_with("vault."), "{c}");
            }
            let acts = row_actions(kind);
            // nothing needs the mouse: every inline action is in the menu too
            for (_, c, _) in acts.iter().filter(|(a, _, _)| *a != CAct::More) {
                assert!(menu.iter().any(|(_, m)| m == c), "{kind:?}: {c} is in the menu");
            }
            assert_eq!(acts.last().map(|a| a.0), Some(CAct::More), "More is last");
            for (a, c, tip) in acts {
                assert_eq!(a.command(), *c);
                assert!(!tip.is_empty());
            }
        }
    }
}

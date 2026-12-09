//! The six built-in features that can be switched off:
//! Agents, Terminal agents, Collaboration, Vault, Remote development and Language servers.
//! Terminal agents needs Agents ([`Feature::needs`]): its own
//! switch is kept while Agents is off, and it is in effect only while both are on.
//!
//! The switches are user settings (`ferrum.features.<id>`), read from the user layer only: a
//! workspace or folder setting can never turn a feature on or off. [`Features::from_user`]
//! reads the settings already in memory; it never touches the disk. This module holds the
//! switches, reads them, and turns a feature on or off in a running window ([`set`]); each place
//! that obeys a switch asks [`Features::on`] or refuses through [`refused`].

use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use ferrum_workspace::Settings;
use ferrum_workspace::settings::lookup;
use serde_json::{Map, Value, json};
use std::sync::{Mutex, Once};

/// Whether the Vault switch exists in the app. While this is `false`, the Extensions view shows
/// no Vault row, the first-run step no Vault checkbox, and no `ferrum.features.vault` key is
/// written. [`Feature::ALL`] keeps six entries either way.
pub const VAULT_SWITCH_BUILT: bool = true;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Feature {
    Agents,
    /// Command-line agents run in a chat whose body is a terminal.
    /// Needs Agents.
    TerminalAgents,
    Collaboration,
    Vault,
    Remote,
    LanguageServers,
}

impl Feature {
    pub const ALL: [Feature; 6] = [Feature::Agents, Feature::TerminalAgents, Feature::Collaboration, Feature::Vault, Feature::Remote, Feature::LanguageServers];

    fn index(self) -> usize {
        self as usize
    }

    pub fn id(self) -> &'static str {
        match self {
            Feature::Agents => "agents",
            Feature::TerminalAgents => "terminalAgents",
            Feature::Collaboration => "collaboration",
            Feature::Vault => "vault",
            Feature::Remote => "remote",
            Feature::LanguageServers => "languageServers",
        }
    }

    /// The user setting that switches the feature.
    pub fn setting(self) -> &'static str {
        match self {
            Feature::Agents => "ferrum.features.agents",
            Feature::TerminalAgents => "ferrum.features.terminalAgents",
            Feature::Collaboration => "ferrum.features.collaboration",
            Feature::Vault => "ferrum.features.vault",
            Feature::Remote => "ferrum.features.remote",
            Feature::LanguageServers => "ferrum.features.languageServers",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Feature::Agents => "Agents",
            Feature::TerminalAgents => "Terminal agents",
            Feature::Collaboration => "Collaboration",
            Feature::Vault => "Vault",
            Feature::Remote => "Remote development",
            Feature::LanguageServers => "Language servers",
        }
    }

    /// The context key that is true while the feature is on.
    pub fn context_key(self) -> &'static str {
        match self {
            Feature::Agents => "ferrum.feature.agents",
            Feature::TerminalAgents => "ferrum.feature.terminalAgents",
            Feature::Collaboration => "ferrum.feature.collaboration",
            Feature::Vault => "ferrum.feature.vault",
            Feature::Remote => "ferrum.feature.remote",
            Feature::LanguageServers => "ferrum.feature.languageServers",
        }
    }

    /// What is shown where a turned-off feature was asked for.
    pub fn off_text(self) -> &'static str {
        match self {
            Feature::Agents => "Agents is turned off. Turn it on in the Extensions view, Built-in section.",
            Feature::TerminalAgents => "Terminal agents is turned off. Turn it on in the Extensions view, Built-in section.",
            Feature::Collaboration => "Collaboration is turned off. Turn it on in the Extensions view, Built-in section.",
            Feature::Vault => "Vault is turned off. Turn it on in the Extensions view, Built-in section.",
            Feature::Remote => "Remote development is turned off. Turn it on in the Extensions view, Built-in section.",
            Feature::LanguageServers => "Language servers is turned off. Turn it on in the Extensions view, Built-in section.",
        }
    }

    pub fn from_id(id: &str) -> Option<Feature> {
        Feature::ALL.into_iter().find(|f| f.id() == id)
    }

    /// The feature this one cannot work without: `Some(Feature::Agents)` for
    /// [`Feature::TerminalAgents`], `None` for every other.
    pub fn needs(self) -> Option<Feature> {
        match self {
            Feature::TerminalAgents => Some(Feature::Agents),
            _ => None,
        }
    }
}

/// Why Terminal agents cannot be turned on while Agents is off (the Extensions row, the enable
/// command, the first-run box).
pub const TERMINAL_AGENTS_NEED_AGENTS: &str = "Terminal agents needs Agents. Turn on Agents first.";

/// The one question every terminal-agent path asks: Terminal agents and Agents are both in effect.
/// (Asked first on every listing, resolving and start path, and again right before the
/// spawn; the dump `/agent/terminal/feature` tests it.)
pub fn terminal_agents_on(wb: &Workbench) -> bool {
    terminal_agents_in(wb.features)
}

/// [`terminal_agents_on`] on a given state.
fn terminal_agents_in(f: Features) -> bool {
    f.on(Feature::TerminalAgents) && f.on(Feature::Agents)
}

/// The text to show where a terminal agent was asked for and the feature is not in effect:
/// Agents' off text while Agents is off, else Terminal agents'.
/// (Shown where a start was refused.)
pub fn terminal_agents_off_text(wb: &Workbench) -> &'static str {
    match wb.features.on(Feature::Agents) {
        false => Feature::Agents.off_text(),
        true => Feature::TerminalAgents.off_text(),
    }
}

/// Which features are on: one bit each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Features(u8);

impl Features {
    pub fn all() -> Features {
        Features((1u8 << Feature::ALL.len()) - 1)
    }

    /// No feature: what [`Workbench::features_installed`] starts as.
    pub fn none() -> Features {
        Features(0)
    }

    pub fn on(self, f: Feature) -> bool {
        self.0 & (1 << f.index()) != 0
    }

    pub fn with(self, f: Feature, on: bool) -> Features {
        let bit = 1u8 << f.index();
        Features(if on { self.0 | bit } else { self.0 & !bit })
    }

    /// Read the switches from the user layer of `s` (never the workspace layer; nothing is read
    /// from disk): the state in effect. A value that is not a boolean is invalid: the feature
    /// keeps its default state (on) and one warning per key per process is logged. Agents is
    /// also off while `ferrum.agent.enabled` is `false`. A feature whose [`Feature::needs`] is
    /// off is off (Terminal agents while Agents is off); no other feature needs another: Vault
    /// has a view of its own and works with Agents off.
    pub fn from_user(s: &Settings) -> Features {
        Features::from_user_with(s, *FIRST_START_OVERLAY.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// What each switch says on its own (for every feature but Terminal agents the same as
    /// [`Features::from_user`]): the state the Extensions view and the switch commands compare a
    /// request for Terminal agents against while Agents is off.
    pub fn own(s: &Settings) -> Features {
        Features::own_with(s, *FIRST_START_OVERLAY.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// [`Features::from_user`] with `overlay`: the defaults a failed first-start write could not
    /// save. They stand for each offered feature whose key is absent from the user layer, so a key
    /// the user's own later write puts there wins.
    fn from_user_with(s: &Settings, overlay: Option<Features>) -> Features {
        let own = Features::own_with(s, overlay);
        Feature::ALL.into_iter().fold(own, |acc, f| match f.needs() {
            Some(n) if !own.on(n) => acc.with(f, false),
            _ => acc,
        })
    }

    fn own_with(s: &Settings, overlay: Option<Features>) -> Features {
        let user = s.user_layer();
        let mut out = Features::all();
        for f in Feature::ALL {
            match lookup(user, f.setting()) {
                Some(Value::Bool(b)) => out = out.with(f, b),
                None if f != Feature::Vault || VAULT_SWITCH_BUILT => {
                    if let Some(o) = overlay {
                        out = out.with(f, o.on(f));
                    }
                }
                _ => {}
            }
        }
        if lookup(user, "ferrum.agent.enabled") == Some(Value::Bool(false)) {
            out = out.with(Feature::Agents, false);
        }
        warn_invalid(user);
        out
    }
}

/// Set at start when the first-start write of the defaults failed (a read-only config dir): the
/// defaults the first-run page shows, which [`Features::from_user`] then applies to every feature
/// the settings say nothing about, so the process, the window and the page agree. A later choice
/// that cannot be saved either replaces it ([`keep_unsaved_choice`]).
static FIRST_START_OVERLAY: Mutex<Option<Features>> = Mutex::new(None);

/// The first-run page's Continue could not save the user's choice: the session follows that choice,
/// not the defaults the first failed write left.
pub fn keep_unsaved_choice(choice: Features) {
    *FIRST_START_OVERLAY.lock().unwrap_or_else(|e| e.into_inner()) = Some(choice);
}

/// Whether this process started with neither a user `settings.json` nor a state store file
/// (recorded once, before anything writes either; install choices are imported only then).
static FIRST_START: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

pub fn first_start() -> bool {
    FIRST_START.get().copied().unwrap_or(false)
}

/// Neither a user `settings.json` nor a state store file in `dir`.
fn first_start_in(dir: &std::path::Path) -> bool {
    !dir.join("settings.json").exists() && !dir.join("state.json").exists()
}

/// The switches as the user's settings file says them, read once at the start of the process
/// (`main`, right after the log is up so that a warning reaches it). Also records whether this
/// is a genuine first start.
pub fn at_process_start() -> Features {
    let first = first_start_in(&ferrum_workspace::settings::config_dir());
    let _ = FIRST_START.set(first);
    let mut settings = Settings::load_default(None);
    // The marker files are read only on a first start, here, before the window exists (a handful of
    // `exists` calls).
    let install = if first { crate::components::install_dir() } else { None };
    let defaults = install.as_deref().map_or_else(default_choice, first_run_defaults);
    let _ = FIRST_RUN.set((needs_first_run_choice(&settings, first), defaults));
    // (After `needs_first_run_choice` above, which saw the settings as they were.)
    if let Some(overlay) = write_first_start(&mut settings, first, defaults) {
        keep_unsaved_choice(overlay);
    }
    Features::from_user(&settings)
}


// ------------------------------------------------------------------------------------- install choices
/// The markers the installers leave: `<install dir>/features/installed` says the installer ran;
/// `<install dir>/features/<id>` says that feature was chosen.
fn marker(install_dir: &std::path::Path, name: &str) -> bool {
    install_dir.join("features").join(name).exists()
}

/// The features whose switch exists in the app: the ones the install choices and the first-run
/// step cover (Vault only once [`VAULT_SWITCH_BUILT`]).
pub fn offered() -> impl Iterator<Item = Feature> {
    Feature::ALL.into_iter().filter(|f| *f != Feature::Vault || VAULT_SWITCH_BUILT)
}

fn has_feature_key(user: &Map<String, Value>) -> bool {
    ferrum_workspace::settings::flatten_layer(user).iter().any(|(k, _)| k.starts_with("ferrum.features."))
}

/// The first-run defaults written into the user settings on a genuine first start: `defaults` is
/// what the installer chose ([`first_run_defaults`]: its markers, when `installed` exists),
/// otherwise every offered feature on except Collaboration. Only when `first_start` and the user
/// layer has no `ferrum.features.` key (an upgrade never writes). Writes the key of every offered
/// feature (no Vault key while [`VAULT_SWITCH_BUILT`] is false). `Ok(true)` if it wrote, `Err` when
/// the write failed. (`ferrum.agent.enabled: false` is still read after these keys, so it keeps
/// Agents off.)
fn write_defaults(settings: &mut Settings, first_start: bool, defaults: Features) -> anyhow::Result<bool> {
    if !first_start || has_feature_key(settings.user_layer()) {
        return Ok(false);
    }
    if settings.user_path().exists() {
        offered().try_for_each(|f| settings.set_user(f.setting(), Value::Bool(defaults.on(f))))?;
    } else {
        // No file yet: all the keys in one atomic write.
        let obj: Map<String, Value> = offered().map(|f| (f.setting().to_string(), Value::Bool(defaults.on(f)))).collect();
        let path = settings.user_path().to_path_buf();
        let text = serde_json::to_string_pretty(&Value::Object(obj)).unwrap_or_default() + "\n";
        let r = ferrum_workspace::util::write_atomic(&path, text.as_bytes());
        settings.reload_from_disk();
        r?;
    }
    Ok(true)
}

/// The first-start write. When it fails (a read-only config dir) the defaults are returned, to stand
/// in memory for the session ([`FIRST_START_OVERLAY`]), and the error is kept for the window
/// ([`take_import_error`]).
fn write_first_start(settings: &mut Settings, first_start: bool, defaults: Features) -> Option<Features> {
    match write_defaults(settings, first_start, defaults) {
        Ok(true) => {
            log::info!("the first-run feature defaults were written into the user settings");
            None
        }
        Ok(false) => None,
        Err(e) => {
            // Ferrum keeps no log file: the window says so once it exists.
            *IMPORT_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("{e:#}"));
            Some(defaults)
        }
    }
}

static IMPORT_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// The error of the write at start, once (the window shows it).
pub fn take_import_error() -> Option<String> {
    IMPORT_ERROR.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// What the first-run step starts from when nothing is known: everything but Collaboration.
pub fn default_choice() -> Features {
    Features::all().with(Feature::Collaboration, false)
}

/// What the first-run step shows ticked: the installer's markers, else [`default_choice`].
pub fn first_run_defaults(install_dir: &std::path::Path) -> Features {
    if !marker(install_dir, "installed") {
        return default_choice();
    }
    Feature::ALL.into_iter().fold(Features::none(), |acc, f| acc.with(f, marker(install_dir, f.id())))
}

/// Is the install-choices step of the first-run page needed? On a genuine first start, when the
/// user layer (as it was before anything was imported) has no feature switch.
pub fn needs_first_run_choice(settings: &Settings, first_start: bool) -> bool {
    first_start && !has_feature_key(settings.user_layer())
}

/// Recorded by [`at_process_start`]: whether the first-run page offers the features, and what it
/// shows ticked.
static FIRST_RUN: std::sync::OnceLock<(bool, Features)> = std::sync::OnceLock::new();

pub fn first_run_choice() -> (bool, Features) {
    FIRST_RUN.get().copied().unwrap_or((false, default_choice()))
}

/// The start flags that name a feature (`--agent` is not one: see [`agent_flag_notice`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct CliFlags {
    /// `--join`
    pub join: bool,
    /// `--remote` or `--folder-uri`
    pub remote: bool,
}

/// The text to print (and exit with code 2) when a flag names a feature that is off.
pub fn refuse_cli(feats: Features, flags: &CliFlags) -> Option<String> {
    if flags.join && !feats.on(Feature::Collaboration) {
        return Some(Feature::Collaboration.off_text().to_string());
    }
    if flags.remote && !feats.on(Feature::Remote) {
        return Some(Feature::Remote.off_text().to_string());
    }
    None
}

/// `--agent` was given and Agents is off: the window is the IDE and says so.
pub fn agent_flag_notice(feats: Features, agent_flag: bool) -> bool {
    agent_flag && !feats.on(Feature::Agents)
}

/// The switch keys of `user` whose value is not a boolean, in [`Feature::ALL`] order.
fn invalid_keys(user: &Map<String, Value>) -> Vec<&'static str> {
    Feature::ALL.into_iter().filter(|f| matches!(lookup(user, f.setting()), Some(v) if !v.is_boolean())).map(Feature::setting).collect()
}

/// Log each invalid key once per process, however often the settings are read.
fn warn_invalid(user: &Map<String, Value>) {
    // six: Terminal agents is a feature of its own
    static WARNED: [Once; 6] = [Once::new(), Once::new(), Once::new(), Once::new(), Once::new(), Once::new()];
    for key in invalid_keys(user) {
        if let Some(f) = Feature::ALL.into_iter().find(|f| f.setting() == key) {
            WARNED[f.index()].call_once(|| log::warn!("{key} must be true or false; using the default"));
        }
    }
}

/// Entry points that refused a switched-off feature (site names, in order), for tests: the dump
/// shows them as `/featuresRefused`. Only the guards call this, so a test that expects a site in it
/// fails when the guard is removed.
static REFUSED: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());

/// Is `f` off? The one check every entry point makes before it starts anything: one in-memory
/// read in a normal run (no lock, no allocation: some guards sit on per-keystroke paths while
/// Agents is off). Only in script mode is `site` also recorded, for the tests.
#[inline]
pub fn refused(wb: &Workbench, f: Feature, site: &'static str) -> bool {
    if wb.features.on(f) {
        return false;
    }
    if wb.start.test_mode {
        record_refusal(site);
    }
    true
}

#[cold]
fn record_refusal(site: &'static str) {
    if let Ok(mut v) = REFUSED.lock()
        && v.len() < 256
    {
        v.push(site);
    }
}

pub fn refused_sites() -> Vec<&'static str> {
    REFUSED.lock().map(|v| v.clone()).unwrap_or_default()
}

/// Install a feature: run its install function inside the feature's command scope, record the
/// views it registers in `wb.feature_views`, once per process. A feature that is off is not
/// installed at all: no view, extension, decoration, subscription or command. A feature switched
/// on later in the window is installed then ([`apply`]); one that was installed and switched off
/// again keeps its commands (the registry hides them) and its views wait in `wb.feature_stash`.
pub fn install(wb: &mut Workbench, f: Feature) {
    if !wb.features.on(f) || wb.features_installed.on(f) {
        return;
    }
    wb.features_installed = wb.features_installed.with(f, true);
    wb.commands.begin_feature(f);
    // (An install can run inside another's scope: what was being installed is put back after it.)
    let outer = wb.installing.replace(f);
    match f {
        Feature::Agents => {
            crate::agent::install(wb);
            // Agent Mode's own commands belong to Agents; its first-run commands stay core.
            crate::agent_mode::register_agents(wb);
        }
        // The terminal chats' commands, tagged `terminalAgents`.
        Feature::TerminalAgents => {
            crate::agent::termchat::register(wb);
            // Add Terminal Agent..., Manage Terminal Agents...
            crate::agent::termchat::form::register(wb);
        }
        // The Collaboration commands are registered, tagged, with the built-in ones.
        Feature::Collaboration => {}
        // Vault is installed on its own, with Agents on or off.
        Feature::Vault => {
            crate::vault::install(wb);
            // (a collaboration guest window has no Vault view)
            crate::vault::sync_view(wb);
        }
        Feature::Remote => crate::host::ui::register(wb),
        Feature::LanguageServers => crate::lsp::install(wb),
    }
    wb.installing = outer;
    wb.commands.end_feature();
}

// ------------------------------------------------------------------------------------- live switch

/// The one place the feature state changes: both copies, the window's and the command registry's.
pub fn set_state(wb: &mut Workbench, new: Features) {
    wb.features = new;
    wb.commands.set_features(new);
}

/// A view a switched-off feature registered, kept (not dropped) until the feature is switched on.
pub enum StashedView {
    Sidebar(Box<dyn crate::workbench::views::SidebarView>),
    Aux(Box<dyn crate::workbench::views::SidebarView>),
    Panel(Box<dyn crate::workbench::views::PanelView>),
}

pub struct Stashed {
    pub feature: Feature,
    pub id: &'static str,
    /// Where it sat in its host, so that it comes back in the same place.
    pub index: usize,
    /// It was the host's active view, and the host (the Secondary Side Bar) was shown.
    pub was_active: bool,
    pub host_was_visible: bool,
    pub view: StashedView,
}

fn take_from<V: ?Sized>(host: &mut crate::workbench::views::ViewHost<V>, id: &'static str) -> Option<(usize, Box<V>, bool)> {
    let i = host.index_of(id)?;
    // (A view that is out of its slot, running, is left where it is.)
    let v = host.views.get_mut(i)?.take()?;
    host.views.remove(i);
    host.ids.remove(i);
    let was_active = host.active == i;
    if host.active > i {
        host.active -= 1;
    } else if host.active == i {
        host.active = 0;
    }
    Some((i, v, was_active))
}

fn put_back<V: ?Sized>(host: &mut crate::workbench::views::ViewHost<V>, id: &'static str, index: usize, v: Box<V>, was_active: bool, was_visible: bool) {
    if host.index_of(id).is_some() {
        return;
    }
    let at = index.min(host.ids.len());
    host.ids.insert(at, id);
    host.views.insert(at, Some(v));
    if was_active {
        host.active = at;
    } else if host.active >= at && host.ids.len() > 1 {
        host.active += 1;
    }
    if was_visible {
        host.visible = true;
    }
}

/// Take the views `f` registered out of the side bars and the panel.
pub(crate) fn stash_views(wb: &mut Workbench, f: Feature) {
    // Last registered first: each view's index is then the one it had when all were there.
    let ids: Vec<&'static str> = wb.feature_views.iter().rev().filter(|(g, _)| *g == f).map(|(_, id)| *id).collect();
    let mut found: Vec<Stashed> = Vec::new();
    let (side_vis, aux_vis, panel_vis) = (wb.sidebar.visible, wb.aux.visible, wb.panel.visible);
    for id in ids {
        if let Some((index, v, was_active)) = take_from(&mut wb.sidebar, id) {
            // (Vault's view never comes back as the active one: showing it starts the service, and
            // switching a feature on must not start anything)
            let was_active = was_active && f != Feature::Vault;
            found.push(Stashed { feature: f, id, index, was_active, host_was_visible: side_vis, view: StashedView::Sidebar(v) });
        }
        if let Some((index, v, was_active)) = take_from(&mut wb.aux, id) {
            found.push(Stashed { feature: f, id, index, was_active, host_was_visible: aux_vis, view: StashedView::Aux(v) });
        }
        if let Some((index, v, was_active)) = take_from(&mut wb.panel, id) {
            found.push(Stashed { feature: f, id, index, was_active, host_was_visible: panel_vis, view: StashedView::Panel(v) });
        }
    }
    wb.feature_stash.extend(found);
    // A side bar with nothing in it is not shown.
    if wb.aux.views.is_empty() {
        wb.aux.visible = false;
        if wb.focus == crate::workbench::Focus::Aux {
            wb.focus = crate::workbench::Focus::Editor;
        }
    }
}

/// Put the views of `f` back where they were.
pub(crate) fn unstash_views(wb: &mut Workbench, f: Feature) {
    let (mine, rest): (Vec<Stashed>, Vec<Stashed>) = std::mem::take(&mut wb.feature_stash).into_iter().partition(|s| s.feature == f);
    wb.feature_stash = rest;
    let mut mine = mine;
    // Lowest index first: each goes in at its own place.
    mine.sort_by_key(|s| s.index);
    for s in mine {
        match s.view {
            // (Only the Secondary Side Bar is hidden when it empties; the others keep their own state.)
            StashedView::Sidebar(v) => put_back(&mut wb.sidebar, s.id, s.index, v, s.was_active, false),
            StashedView::Aux(v) => put_back(&mut wb.aux, s.id, s.index, v, s.was_active, s.host_was_visible),
            StashedView::Panel(v) => put_back(&mut wb.panel, s.id, s.index, v, s.was_active, false),
        }
    }
}

/// What is in use in the window that turning `f` off would stop: a question for each.
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    pub message: String,
    pub detail: String,
    /// The first button; the second is always Cancel.
    pub button: &'static str,
}

/// (enabled routines, of them those that also run while Ferrum is closed: they are in the system
/// scheduler).
fn enabled_routines(wb: &Workbench) -> (usize, usize) {
    let on = wb.agent.custom.routines.list.iter().filter(|r| r.enabled);
    (on.clone().count(), on.filter(|r| r.when_closed).count())
}

/// A remote window of this process that Remote development owns (a collaboration guest window is
/// Collaboration's).
fn remote_window(wb: &Workbench) -> bool {
    wb.host.is_remote() && !wb.host.is_collab()
}

fn turn_running(wb: &Workbench) -> bool {
    wb.agent.conns.keys().any(|a| crate::agent::send::turn_running(wb, a))
}

/// What turning `f` off ends in this window: (as a sentence of the question, as a sentence of the
/// notice after the fact).
fn ends(wb: &Workbench, f: Feature) -> Vec<(&'static str, &'static str)> {
    const SESSION: (&str, &str) = ("The collaboration session ends.", "The collaboration session ended.");
    const TURN: (&str, &str) = ("The running agent turn stops.", "The running agent turn was stopped.");
    let mut out = Vec::new();
    match f {
        Feature::Vault => {
            let u = crate::vault::in_use(wb);
            if u.prompt {
                out.push(("The open Vault prompt closes.", "The open Vault prompt was closed."));
            }
            if u.form {
                out.push(("The template form with unsaved changes closes.", "The template form with unsaved changes was closed."));
            }
            if u.import {
                out.push(("The key import in progress ends; if its request was already sent, it still finishes.", "The key import in progress ended; if its request was already sent, it still finished."));
            }
            if u.save_test {
                out.push(("The key test in progress stops; the keys are not saved.", "The key test in progress was stopped; the keys were not saved."));
            }
            if u.tests {
                out.push(("The running key test stops.", "The running key test was stopped."));
            }
        }
        Feature::Collaboration if wb.collab.host.is_some() || wb.collab.guest.is_some() => out.push(SESSION),
        Feature::Agents if turn_running(wb) => out.push(TURN),
        Feature::TerminalAgents if crate::agent::termchat::running(wb) > 0 => out.push(("The running terminal agents stop.", "The running terminal agents were stopped.")),
        Feature::Remote if remote_window(wb) => {
            out.push(("The remote folder is closed.", "The remote folder was closed."));
            // Closing the folder also ends what this window hosts and runs.
            if wb.collab.host.is_some() {
                out.push(SESSION);
            }
            if turn_running(wb) {
                out.push(TURN);
            }
        }
        _ => {}
    }
    out
}

/// The notice for the settings turning Remote off in a remote window, from what is running now
/// (what the switch is about to end); `None` when nothing is remote.
pub fn remote_off_notice(wb: &Workbench) -> Option<String> {
    let said: Vec<&str> = ends(wb, Feature::Remote).into_iter().map(|e| e.1).collect();
    (!said.is_empty()).then(|| format!("{} was turned off in the settings. {}", Feature::Remote.title(), said.join(" ")))
}

fn routines_stop(n: usize) -> String {
    format!("{n} scheduled {} will stop.", if n == 1 { "routine" } else { "routines" })
}

fn routines_removed(n: usize) -> String {
    if n == 1 { "1 scheduled routine was removed from the system scheduler.".into() } else { format!("{n} scheduled routines were removed from the system scheduler.") }
}

/// The questions to ask before `f` is turned off, in the order they are asked.
pub fn in_use(wb: &Workbench, f: Feature) -> Vec<Ask> {
    let mut out = Vec::new();
    match f {
        Feature::Collaboration => {
            if !ends(wb, f).is_empty() {
                out.push(Ask { message: "End the collaboration session to turn Collaboration off?".into(), detail: String::new(), button: "End session and turn off" });
            }
        }
        Feature::Agents => {
            if turn_running(wb) {
                out.push(Ask { message: "Stop the running agent turn?".into(), detail: "Agents is being turned off.".into(), button: "Stop and turn off" });
            }
            let (n, k) = enabled_routines(wb);
            if n > 0 {
                let (it, them) = if n == 1 { ("It", "it") } else { ("They", "them") };
                let detail = if k == 0 {
                    format!("{it} run{} only while Ferrum is open.", if n == 1 { "s" } else { "" })
                } else if k == n {
                    format!("{it} {} removed from the system scheduler. Turning Agents on again registers {them} again.", if n == 1 { "is" } else { "are" })
                } else {
                    format!("{k} of them {} removed from the system scheduler; the others run only while Ferrum is open. Turning Agents on again registers {} again.", if k == 1 { "is" } else { "are" }, if k == 1 { "it" } else { "them" })
                };
                out.push(Ask { message: routines_stop(n), detail, button: "Turn off" });
            }
        }
        Feature::Remote => {
            if remote_window(wb) {
                let more: Vec<&str> = ends(wb, f).into_iter().skip(1).map(|e| e.0).collect();
                out.push(Ask { message: "Turning Remote development off closes the remote folder of this window.".into(), detail: more.join(" "), button: "Close folder and turn off" });
            }
        }
        Feature::TerminalAgents => {
            let n = crate::agent::termchat::running(wb);
            if n > 0 {
                let message = if n == 1 { "Stop the running terminal agent?" } else { "Stop the running terminal agents?" };
                out.push(Ask { message: message.into(), detail: "Terminal agents is being turned off.".into(), button: "Stop and turn off" });
            }
        }
        Feature::Vault => out.extend(vault_ask(wb, "Vault is being turned off.")),
        Feature::LanguageServers => {}
    }
    out
}

/// The question about what is in use in Vault, `lead` saying why it stops.
fn vault_ask(wb: &Workbench, lead: &str) -> Option<Ask> {
    let said: Vec<&str> = ends(wb, Feature::Vault).into_iter().map(|e| e.0).collect();
    (!said.is_empty()).then(|| Ask { message: "Close what Vault has open and stop its work?".into(), detail: format!("{lead} {}", said.join(" ")), button: "Stop and turn off" })
}

/// Turn `f` on or off from the user's own action (a command, a button): when something is in use
/// the user is asked first, one modal question at a time, and Cancel leaves everything as it was and
/// writes nothing. Then the user setting is written and the change applied. Turning on only changes
/// the setting.
pub fn set(wb: &mut Workbench, cx: &mut Cx, f: Feature, on: bool) {
    if f == Feature::Vault && !VAULT_SWITCH_BUILT {
        wb.notify(crate::notify::Level::Info, "Vault cannot be switched in this build.");
        return;
    }
    // Terminal agents cannot be turned on while Agents is off: nothing is written.
    if on && f.needs().is_some_and(|n| !wb.features.on(n)) {
        wb.notify(crate::notify::Level::Info, TERMINAL_AGENTS_NEED_AGENTS);
        return;
    }
    if shown_on(wb, f) == on {
        return;
    }
    let asks = if on { Vec::new() } else { in_use(wb, f) };
    if asks.is_empty() {
        commit(wb, cx, f, on);
    } else {
        ask_then_commit(wb, f, asks);
    }
}

/// What a switch shows and compares a request against: the state in effect; for a feature that
/// needs another ([`Feature::needs`]), what its own switch says ([`Features::own`]: turning it off
/// while Agents is off still writes its own key).
pub fn shown_on(wb: &Workbench, f: Feature) -> bool {
    match f.needs() {
        Some(_) => Features::own(&wb.settings).on(f),
        None => wb.features.on(f),
    }
}

/// Ask the first of `asks` (never empty); the answer to the last one commits.
fn ask_then_commit(wb: &mut Workbench, f: Feature, asks: Vec<Ask>) {
    ask_next(wb, f, asks.clone(), asks);
}

/// `all`: what was asked first. A question can wait behind a dialog, so after the last answer what
/// is in use is looked at again: if it changed, the user is asked about what is in use now.
fn ask_next(wb: &mut Workbench, f: Feature, mut asks: Vec<Ask>, all: Vec<Ask>) {
    let ask = asks.remove(0);
    let m = crate::modal::Modal::new(&ask.message, &ask.detail, &[ask.button, "Cancel"], 1, move |wb, cx, i| {
        if i != 0 {
            return;
        }
        if !asks.is_empty() {
            return ask_next(wb, f, asks, all);
        }
        let fresh = in_use(wb, f);
        if fresh.is_empty() || fresh == all {
            commit(wb, cx, f, false);
        } else {
            ask_then_commit(wb, f, fresh);
        }
    });
    wb.show_modal(m);
}

/// Write the user setting and apply what it says now.
fn commit(wb: &mut Workbench, cx: &mut Cx, f: Feature, on: bool) {
    let write = |wb: &mut Workbench, key: &str| match wb.settings.set_user(key, Value::Bool(on)) {
        Ok(()) => true,
        Err(e) => {
            wb.notify(crate::notify::Level::Error, &format!("Could not save settings: {e:#}"));
            false
        }
    };
    if !write(wb, f.setting()) {
        return;
    }
    // The older switch of Agents also keeps them off: turning them on clears it.
    if f == Feature::Agents && on && lookup(wb.settings.user_layer(), "ferrum.agent.enabled") == Some(Value::Bool(false)) {
        // (Removed, not set to true: the old key is gone.)
        if let Err(e) = wb.settings.remove_user("ferrum.agent.enabled") {
            wb.notify(crate::notify::Level::Error, &format!("Could not save settings: {e:#}"));
            return;
        }
    }
    let new = Features::from_user(&wb.settings);
    change(wb, cx, new, false);
    wb.apply_settings(cx);
}

/// The settings were reloaded (a hand edit, the Settings editor, a folder opened): bring the window
/// to the switches they say. No question is asked: nobody clicked. What is in use is stopped.
pub fn apply(wb: &mut Workbench, cx: &mut Cx, new: Features) {
    change(wb, cx, new, true);
}

/// `announce`: the change came from the settings, not from an answer: say what was done to the
/// routines.
fn change(wb: &mut Workbench, cx: &mut Cx, new: Features, announce: bool) {
    let old = wb.features;
    if new == old {
        return;
    }
    for f in Feature::ALL {
        if old.on(f) && !new.on(f) {
            turn_off(wb, cx, f, announce);
        }
    }
    for f in Feature::ALL {
        if !old.on(f) && new.on(f) {
            turn_on(wb, cx, f);
        }
    }
    wb.update_builtin_status();
    cx.request_redraw();
}

fn turn_off(wb: &mut Workbench, cx: &mut Cx, f: Feature, announce: bool) {
    log::info!("{} turned off", f.title());
    // What this ends, found before it is stopped: a change from the settings asks nothing, so it says.
    let mut said: Vec<String> = if announce { ends(wb, f).into_iter().map(|e| e.1.to_string()).collect() } else { Vec::new() };
    // Reconnect and Retry notices that are already on screen would only refuse now.
    if f == Feature::Remote {
        for k in [crate::host::ui::TOAST_DISCONNECTED, crate::host::ui::TOAST_FAILED, crate::host::ui::TOAST_SAVE_OFFLINE, crate::host::ui::TOAST_SAVE_INCOMPLETE] {
            wb.toasts.dismiss_key(k);
        }
    }
    if f == Feature::Collaboration {
        wb.toasts.dismiss_key("collab.failed");
        wb.toasts.dismiss_key(crate::collab::guest::TOAST_FAILED);
    }
    match f {
        Feature::Agents => {
            // Before the switch changes: afterwards these paths are refused. The routines leave the
            // OS scheduler (on its own thread), and the history writer gets its last write.
            let ids: Vec<String> = wb.agent.custom.routines.list.iter().filter(|r| r.enabled && r.when_closed).map(|r| r.id.clone()).collect();
            let n = ids.len();
            for id in ids {
                crate::routines::unregister(wb, &id);
            }
            crate::agent::history::flush_and_stop(wb);
            // what the chat view shows on top of the chat goes with it
            wb.dropdown = None;
            wb.agent.history.tab = None;
            // A window in Agent Mode is only a chat: it becomes the IDE before the chat goes.
            if wb.mode == crate::agent_mode::WindowMode::Agent {
                crate::agent_mode::open_in_editor(wb, cx, None);
            }
            set_state(wb, wb.features.with(f, false));
            crate::agent::stop_all(wb, "Agents turned off");
            // (no connection is left; what a later one is told follows the switch)
            crate::vault::hub::refresh_attachments(wb);
            crate::routines::stop(wb);
            stash_views(wb, f);
            if announce && n > 0 {
                said.push(routines_removed(n));
            }
        }
        Feature::Collaboration => {
            set_state(wb, wb.features.with(f, false));
            if wb.collab.host.is_some() {
                crate::collab::session::end(wb, 1);
            }
            if wb.collab.guest.is_some() {
                crate::collab::guest::leave(wb, cx);
            }
            sync_url_handler(wb, false);
            stash_views(wb, f);
        }
        Feature::Remote => {
            set_state(wb, wb.features.with(f, false));
            if remote_window(wb) {
                // Through the unsaved-changes prompt: if the user keeps the window, it stays what it
                // was (connected), and the remote menu, Close Remote Connection and Reopen Folder Locally (core
                // commands) are the ways out.
                // `announce`: the notice is posted when the switch completes, here or after the prompt.
                wb.switch_host_noted(cx, crate::host::ui::HostTarget::Local(None), announce);
                said.clear();
            }
            stash_views(wb, f);
        }
        Feature::LanguageServers => {
            set_state(wb, wb.features.with(f, false));
            crate::lsp::stop_all(wb, "Language servers turned off");
            stash_views(wb, f);
        }
        Feature::TerminalAgents => {
            // (Turning Agents off reaches this too: Terminal agents is not in effect without it.
            // Its own key is never written here.)
            set_state(wb, wb.features.with(f, false));
            // every terminal chat ends; nothing of the setting is read any more
            crate::agent::terminal_agents_changed(wb, cx, false);
        }
        Feature::Vault => {
            // Open prompts and dialogs go through their own cancel paths while the switch is still
            // on, so that the work waiting on them is aborted and what they send (a discard) reaches
            // the service before it is stopped.
            crate::vault::close_open(wb, cx);
            set_state(wb, wb.features.with(f, false));
            // Every call ends while the service still runs (each agent is answered
            // `cancelled`, the service cancels the chats' calls before it stops), and the
            // agents lose the hub (the next process is told nothing, a running one's next
            // call is refused).
            crate::vault::hub::end_all(wb, "Vault turned off");
            crate::vault::hub::refresh_attachments(wb);
            crate::vault::reset_view(wb);
            crate::vault::stop_service(wb, cx);
            // What the callbacks of the stopped requests opened, in their turn.
            crate::vault::close_open(wb, cx);
            stash_views(wb, f);
            crate::vault::leave_page(wb);
        }
    }
    if announce && !said.is_empty() {
        let lead = format!("{} was turned off in the settings.", f.title());
        wb.notify(crate::notify::Level::Info, &format!("{lead} {}", said.join(" ")));
    }
}

fn turn_on(wb: &mut Workbench, cx: &mut Cx, f: Feature) {
    log::info!("{} turned on", f.title());
    set_state(wb, wb.features.with(f, true));
    if f == Feature::Vault {
        // installs the view on the first time, else the view comes back from the stash (unless the
        // window is a collaboration guest: it has none)
        install(wb, f);
        crate::vault::sync_view(wb);
    } else if wb.features_installed.on(f) {
        unstash_views(wb, f);
    } else {
        install(wb, f);
    }
    // what the next Claude Code process is told follows the switch (Vault, Agents)
    crate::vault::hub::refresh_attachments(wb);
    match f {
        Feature::Agents => {
            crate::agent::reload_settings(wb);
            wb.agent.chat_dirty = true;
            // What turning Agents off took out of the OS scheduler goes back in.
            let again: Vec<ferrum_agent::routines::Routine> = wb.agent.custom.routines.list.iter().filter(|r| r.enabled && r.when_closed).cloned().collect();
            for r in &again {
                crate::routines::register(wb, r);
            }
            crate::routines::resume(wb);
        }
        Feature::TerminalAgents => crate::agent::terminal_agents_changed(wb, cx, true),
        Feature::Collaboration => sync_url_handler(wb, true),
        Feature::LanguageServers => crate::lsp::settings_changed(wb),
        Feature::Remote | Feature::Vault => {}
    }
}

/// Collaboration was switched: register or remove the `ferrum://` handler, on its own thread.
fn sync_url_handler(wb: &Workbench, on: bool) {
    if let (Some(reg), Ok(exe)) = (wb.url_handler.clone(), std::env::current_exe()) {
        crate::url_handler::sync(reg, on, exe);
    }
}

/// At start-up with Collaboration on: the key may have been removed (an MSI uninstall, also during an
/// upgrade) or name a copy that moved. The thread writes only when the command is missing or wrong.
pub fn url_handler_at_start(wb: &Workbench) {
    if wb.features.on(Feature::Collaboration) {
        sync_url_handler(wb, true);
    }
}

/// `ferrum.features.enable` / `ferrum.features.disable` (core commands, category "Extensions").
pub fn register_commands(r: &mut crate::commands::CommandRegistry) {
    use crate::commands::Command;
    for (id, title, on) in [("ferrum.features.enable", "Enable Built-in Feature...", true), ("ferrum.features.disable", "Disable Built-in Feature...", false)] {
        r.register(
            Command::new(id, title, move |wb, cx, a| match a.get("id").and_then(Value::as_str).and_then(Feature::from_id) {
                Some(f) => set(wb, cx, f, on),
                None => pick(wb, on),
            })
            .category("Extensions"),
        );
    }
}

/// Without an argument: a quick pick of the features that can change.
fn pick(wb: &mut Workbench, on: bool) {
    use crate::quick_input::QuickItem;
    let items: Vec<QuickItem> = Feature::ALL
        .into_iter()
        .filter(|f| *f != Feature::Vault || VAULT_SWITCH_BUILT)
        .filter(|f| shown_on(wb, *f) != on)
        // (Terminal agents is not offered for turning on while Agents is off.)
        .filter(|f| !on || f.needs().is_none_or(|n| wb.features.on(n)))
        .map(|f| QuickItem { label: f.title().to_string(), id: f.id().to_string(), ..Default::default() })
        .collect();
    if items.is_empty() {
        wb.notify(crate::notify::Level::Info, if on { "Every built-in feature is already on." } else { "Every built-in feature is already off." });
        return;
    }
    crate::quick_input::open_pick(wb, if on { "Enable a built-in feature" } else { "Disable a built-in feature" }, items, move |wb, cx, it| {
        if let Some(f) = Feature::from_id(&it.id) {
            set(wb, cx, f, on);
        }
    });
}

/// Scripted tests only: `workbench.test.featureEntry {"feature": "<id>", "entry": "<name>"}` calls
/// a feature's entry point directly, bypassing the command table (which hides a switched-off
/// feature's commands), to prove that the entry point itself refuses. `"switchOff": true` first
/// changes the state alone ([`set_state`]) and stops nothing: it makes the window a live switch never
/// leaves (a connected remote window with Remote off), to prove the guards that stand behind it. Entries, per feature:
/// collaboration `start` (default), `join` (`"link"`), `copyLinkSsh`, `begin`, `retry`;
/// agents `detect`, `start`, `probe` (the guard's starters, history, `@` search, customize),
/// `spawnWindow`, `vaultStart`, `routine:<register|unregister|run|timer|cloud>` (`"id"`, `"routine"`);
/// remote `reconnect`, `taskExited` (a finished ssh sign-in), `taskExitedOther` (an unrelated
/// task), `menu` (the remote menu), `failedNotice`, `resume`, `startSignIn`, `listing`, `distroList`, `listDistros`; languageServers
/// `install`, `stopAll`. The refusals are listed in `/featuresRefused` of the dump.
pub fn register_test_entry(wb: &mut Workbench) {
    use crate::commands::Command;
    wb.commands.register(
        Command::new("workbench.test.featureEntry", "Feature Entry Point (test)", |wb, cx, a| {
            let Some(f) = a.get("feature").and_then(Value::as_str).and_then(Feature::from_id) else { return };
            if a.get("switchOff").and_then(Value::as_bool).unwrap_or(false) {
                set_state(wb, wb.features.with(f, false));
            }
            let entry = a.get("entry").and_then(Value::as_str).unwrap_or("");
            let link = a.get("link").and_then(Value::as_str).unwrap_or("");
            match (f, entry) {
                (Feature::Collaboration, "join") => crate::collab::guest::start_join_via(wb, cx, link, None),
                (Feature::Collaboration, "copyLinkSsh") => crate::collab::session::copy_link_ssh(wb, cx, a),
                (Feature::Collaboration, "begin") => crate::collab::guest::begin(wb),
                (Feature::Collaboration, "retry") => crate::collab::guest::retry(wb, cx),
                (Feature::Collaboration, _) => crate::collab::session::start(wb, cx, false, None),
                (Feature::Agents, e) => {
                    if !wb.agent.installed {
                        crate::agent::reload_settings(wb);
                    }
                    match e {
                        "start" => {
                            let id = wb.agent.selected.clone();
                            if let Err(why) = crate::agent::start(wb, &id) {
                                wb.notify(crate::notify::Level::Info, &why);
                            }
                        }
                        // A change to the chat history that has not been written yet.
                        "historyDirty" => crate::agent::history::entry_dirty(wb),
                        "probe" => {
                            crate::agent::guard::entry_probe(wb);
                            crate::agent::history::entry_probe(wb);
                            crate::agent::chat::at_files::entry_probe(wb);
                            crate::agent::customize::entry_probe(wb);
                        }
                        "spawnWindow" => crate::agent_mode::nav::spawn_window(wb, vec!["--ide".into()]),
                        // The Vault service (no longer needs Agents).
                        "vaultStart" => crate::vault::ensure_started(wb),
                        r if r.starts_with("routine:") => crate::routines::entry_probe(wb, &r["routine:".len()..], a),
                        _ => crate::agent::ensure_detect(wb, true),
                    }
                }
                (Feature::Remote, "taskExited") => {
                    if let Some(r) = wb.host.remote_mut() {
                        r.phase = crate::host::Phase::SigningIn(String::new());
                    }
                    crate::host::connect::task_exited(wb, crate::host::connect::SIGNIN_TAG, Some(0));
                }
                (Feature::Remote, "taskExitedOther") => {
                    crate::host::connect::task_exited(wb, crate::host::connect::SIGNIN_TAG, Some(0));
                }
                (Feature::Remote, "resume") => {
                    let id = "server-x86_64";
                    if let Some(r) = wb.host.remote_mut() {
                        r.phase = crate::host::Phase::NeedsServer(id.into());
                    }
                    crate::components::server::resume(wb, id);
                }
                (Feature::Remote, "startSignIn") => crate::host::connect::start_sign_in(wb, cx, "test", "true".into(), Vec::new(), "test"),
                (Feature::Remote, "menu") => crate::host::ui::show_menu(wb),
                (Feature::Remote, "failedNotice") => crate::host::ui::show_failed(wb, "test", "refused"),
                (Feature::Remote, "listing") => crate::host::hosts::spawn_listing(wb, "ferrum-test-listing", || crate::host::hosts::Listing::Hosts(Vec::new())),
                (Feature::Remote, "distroList") => crate::host::ui::start_distro_list(wb),
                (Feature::Remote, "listDistros") => {
                    let _ = crate::agent_mode::scratch::list_distros(wb);
                }
                (Feature::Remote, _) => crate::host::reconnect(wb, cx),
                (Feature::LanguageServers, "stopAll") => crate::lsp::stop_all(wb, "test"),
                (Feature::LanguageServers, _) => crate::lsp::install(wb),
                // this window's own write of the list (`value`): no "changed outside" notice for it
                (Feature::TerminalAgents, "setUser") => {
                    if let Err(e) = crate::agent::termchat::set_user(wb, a.get("value").cloned().unwrap_or(Value::Null)) {
                        wb.notify(crate::notify::Level::Warning, &format!("{e:#}"));
                    }
                }
                (Feature::TerminalAgents, _) | (Feature::Vault, _) => {}
            }
        })
        .test_only(),
    );
}

/// `/features` of the state dump: `{"<id>": {"on", "own", "needs", "commands", "registered"}}`:
/// `on` is the state in effect, `own` what the feature's own switch says, `needs` the id of the
/// feature it needs (or null), `registered` what the feature put in the registry, `commands` how
/// many of them are found now.
pub fn dump(wb: &Workbench) -> Value {
    let own = Features::own(&wb.settings);
    let mut m = Map::new();
    for f in Feature::ALL {
        let (registered, commands) = wb.commands.counts(f);
        // (`own` equals `on` for a feature that needs nothing.)
        let own = if f.needs().is_some() { own.on(f) } else { wb.features.on(f) };
        m.insert(f.id().to_string(), json!({"on": wb.features.on(f), "own": own, "needs": f.needs().map(Feature::id), "commands": commands, "registered": registered}));
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write(dir: &Path, rel: &str, text: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn settings_with(user: &str) -> (tempfile::TempDir, Settings) {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "user/settings.json", user);
        let s = Settings::load(d.path().join("user/settings.json"), None);
        (d, s)
    }

    fn settings_with_ws(user: &str, ws: &str) -> (tempfile::TempDir, Settings) {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "user/settings.json", user);
        write(d.path(), "ws/.vscode/settings.json", ws);
        let s = Settings::load(d.path().join("user/settings.json"), Some(&d.path().join("ws")));
        (d, s)
    }


    // ---- install choices

    /// `<install dir>/features/` with the `installed` marker and one file per id in `markers`.
    fn install_with(markers: &[&str]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "features/installed", "");
        for m in markers {
            write(d.path(), &format!("features/{m}"), "");
        }
        d
    }

    fn written(s: &Settings, f: Feature) -> Option<Value> {
        lookup(s.user_layer(), f.setting())
    }

    #[test]
    fn markers_are_copied_on_first_start_only() {
        let inst = install_with(&["agents", "remote"]);
        let (_d, mut s) = settings_with("{}");
        assert!(write_defaults(&mut s, true, first_run_defaults(inst.path())).unwrap());
        assert_eq!(written(&s, Feature::Agents), Some(json!(true)));
        assert_eq!(written(&s, Feature::Remote), Some(json!(true)));
        assert_eq!(written(&s, Feature::Collaboration), Some(json!(false)));
        assert_eq!(written(&s, Feature::LanguageServers), Some(json!(false)));
        assert_eq!(written(&s, Feature::Vault), if VAULT_SWITCH_BUILT { Some(json!(false)) } else { None });
        // the file on disk says the same
        let again = Settings::load(s.user_path().to_path_buf(), None);
        assert_eq!(written(&again, Feature::Collaboration), Some(json!(false)));
        // the upgrade case: the same call on a later start writes nothing
        let (_d2, mut up) = settings_with("{}");
        assert!(!write_defaults(&mut up, false, first_run_defaults(inst.path())).unwrap());
        assert!(Feature::ALL.into_iter().all(|f| written(&up, f).is_none()));
        assert_eq!(std::fs::read_to_string(up.user_path()).unwrap(), "{}");
    }

    #[test]
    fn no_installed_marker_writes_the_defaults_with_collaboration_off() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "features/agents", "");
        let (_s, mut s) = settings_with("{}");
        assert!(write_defaults(&mut s, true, first_run_defaults(d.path())).unwrap());
        for f in offered() {
            assert_eq!(written(&s, f), Some(json!(f != Feature::Collaboration)), "{f:?}");
        }
        assert_eq!(written(&s, Feature::Vault).is_some(), VAULT_SWITCH_BUILT);
        // not a first start: nothing
        let (_s, mut up) = settings_with("{}");
        assert!(!write_defaults(&mut up, false, first_run_defaults(d.path())).unwrap());
    }

    #[test]
    fn a_first_start_without_a_settings_file_writes_all_keys_in_one_file() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Settings::load(d.path().join("cfg/settings.json"), None);
        assert!(write_defaults(&mut s, true, first_run_defaults(d.path())).unwrap());
        let on_disk = std::fs::read_to_string(d.path().join("cfg/settings.json")).unwrap();
        let v: Value = serde_json::from_str(&on_disk).unwrap();
        assert_eq!(v.as_object().unwrap().len(), offered().count(), "{on_disk}");
        assert_eq!(v["ferrum.features.collaboration"], json!(false));
        assert_eq!(written(&s, Feature::Agents), Some(json!(true)), "the in-memory layer follows");
    }

    #[test]
    fn existing_user_key_wins() {
        let inst = install_with(&["agents"]);
        let (_d, mut s) = settings_with(r#"{"ferrum.features.collaboration": true}"#);
        assert!(!write_defaults(&mut s, true, first_run_defaults(inst.path())).unwrap());
        assert_eq!(written(&s, Feature::Collaboration), Some(json!(true)));
        assert_eq!(written(&s, Feature::Agents), None, "nothing else was written");
        let (_d, mut nested) = settings_with(r#"{"ferrum": {"features": {"remote": false}}}"#);
        assert!(!write_defaults(&mut nested, true, first_run_defaults(inst.path())).unwrap(), "a nested key counts too");
    }

    #[test]
    fn upgrade_keeps_collaboration() {
        let inst = install_with(&["agents", "remote", "languageServers"]);
        let (_d, mut s) = settings_with(r#"{"editor.fontSize": 15}"#);
        // an upgrade: the settings file existed, so this is not a first start
        assert!(!write_defaults(&mut s, false, first_run_defaults(inst.path())).unwrap());
        assert!(Feature::ALL.into_iter().all(|f| written(&s, f).is_none()));
        assert!(Features::from_user(&s).on(Feature::Collaboration));
    }

    #[test]
    fn vault_key_is_written_only_when_its_switch_is_built() {
        let inst = install_with(&["agents", "collaboration", "vault", "remote", "languageServers"]);
        let (_d, mut s) = settings_with("{}");
        assert!(write_defaults(&mut s, true, first_run_defaults(inst.path())).unwrap());
        assert_eq!(written(&s, Feature::Vault).is_some(), VAULT_SWITCH_BUILT);
        for f in [Feature::Agents, Feature::Collaboration, Feature::Remote, Feature::LanguageServers] {
            assert_eq!(written(&s, f), Some(json!(true)), "{f:?}");
        }
    }

    #[test]
    fn the_old_agents_key_still_wins_over_an_imported_choice() {
        let inst = install_with(&["agents"]);
        let (_d, mut s) = settings_with(r#"{"ferrum.agent.enabled": false}"#);
        assert!(write_defaults(&mut s, true, first_run_defaults(inst.path())).unwrap());
        assert_eq!(written(&s, Feature::Agents), Some(json!(true)));
        assert!(!Features::from_user(&s).on(Feature::Agents), "ferrum.agent.enabled: false is read after the new keys");
    }

    #[test]
    fn a_failed_first_start_write_gives_the_defaults_to_stand_in_memory() {
        let d = tempfile::tempdir().unwrap();
        // the config dir is a file: the settings path cannot be written
        write(d.path(), "cfg", "not a directory");
        let mut s = Settings::load(d.path().join("cfg/settings.json"), None);
        let defaults = default_choice();
        assert!(write_defaults(&mut s, true, defaults).is_err());
        let overlay = write_first_start(&mut s, true, defaults);
        assert_eq!(overlay, Some(defaults));
        assert!(take_import_error().is_some(), "the window still says the write failed");
        // without the overlay the built-in default (all on) shows; with it the session matches the page
        assert!(Features::from_user_with(&s, None).on(Feature::Collaboration));
        let f = Features::from_user_with(&s, overlay);
        assert!(!f.on(Feature::Collaboration));
        assert!(f.on(Feature::Agents) && f.on(Feature::Remote) && f.on(Feature::LanguageServers));
        // markers that chose only Remote
        let marked = install_with(&["remote"]);
        let f = Features::from_user_with(&s, Some(first_run_defaults(marked.path())));
        assert!(f.on(Feature::Remote) && !f.on(Feature::Agents) && !f.on(Feature::Collaboration));
        // the user's own key wins over the overlay, the others still follow it
        let (_d2, keyed) = settings_with(r#"{"ferrum.features.collaboration": true}"#);
        let f = Features::from_user_with(&keyed, Some(default_choice().with(Feature::Remote, false)));
        assert!(f.on(Feature::Collaboration) && !f.on(Feature::Remote));
        // the old Agents key still wins
        let (_d3, old) = settings_with(r#"{"ferrum.agent.enabled": false}"#);
        assert!(!Features::from_user_with(&old, Some(Features::all())).on(Feature::Agents));
        // not a first start, or a write that worked: no overlay
        assert_eq!(write_first_start(&mut s, false, Features::none()), None);
    }

    #[test]
    fn a_successful_first_start_has_no_overlay() {
        let inst = install_with(&["agents"]);
        let (_d, mut s) = settings_with("{}");
        assert_eq!(write_first_start(&mut s, true, first_run_defaults(inst.path())), None);
        let f = Features::from_user_with(&s, None);
        assert!(f.on(Feature::Agents) && !f.on(Feature::Remote) && !f.on(Feature::Collaboration));
    }

    #[test]
    fn first_run_defaults_follow_the_markers_else_everything_but_collaboration() {
        let none = tempfile::tempdir().unwrap();
        let f = first_run_defaults(none.path());
        for x in Feature::ALL {
            assert_eq!(f.on(x), x != Feature::Collaboration, "{x:?}");
        }
        let inst = install_with(&["remote", "collaboration"]);
        let f = first_run_defaults(inst.path());
        assert!(f.on(Feature::Remote) && f.on(Feature::Collaboration));
        assert!(!f.on(Feature::Agents) && !f.on(Feature::LanguageServers) && !f.on(Feature::Vault));
    }

    #[test]
    fn the_first_run_choice_is_needed_on_a_first_start_without_keys() {
        let (_d, s) = settings_with("{}");
        assert!(needs_first_run_choice(&s, true));
        assert!(!needs_first_run_choice(&s, false), "an upgrade is never asked");
        let (_d, keyed) = settings_with(r#"{"ferrum.features.agents": true}"#);
        assert!(!needs_first_run_choice(&keyed, true));
    }


    #[test]
    fn a_first_start_has_neither_settings_nor_state() {
        let d = tempfile::tempdir().unwrap();
        assert!(first_start_in(d.path()));
        write(d.path(), "settings.json", "{}");
        assert!(!first_start_in(d.path()), "a settings file");
        let e = tempfile::tempdir().unwrap();
        write(e.path(), "state.json", "{}");
        assert!(!first_start_in(e.path()), "a state file");
        // an unrelated file does not count
        let f = tempfile::tempdir().unwrap();
        write(f.path(), "keybindings.json", "[]");
        assert!(first_start_in(f.path()));
    }

    #[test]
    fn defaults_are_all_on() {
        let (_d, s) = settings_with("{}");
        assert_eq!(Features::from_user(&s), Features::all());
    }

    #[test]
    fn user_layer_switches_and_the_workspace_cannot() {
        let (_d, s) = settings_with_ws(r#"{"ferrum.features.collaboration": false}"#, r#"{"ferrum.features.collaboration": true, "ferrum.features.remote": false}"#);
        let f = Features::from_user(&s);
        assert!(!f.on(Feature::Collaboration));
        assert!(f.on(Feature::Remote));
    }

    #[test]
    fn a_workspace_value_alone_changes_nothing() {
        let (_d, s) = settings_with_ws("{}", r#"{"ferrum.features.languageServers": false, "ferrum.features.vault": false, "ferrum.agent.enabled": false}"#);
        assert_eq!(Features::from_user(&s), Features::all());
    }

    #[test]
    fn non_boolean_switch_uses_the_default() {
        let (_d, s) = settings_with(r#"{"ferrum.features.collaboration": "no"}"#);
        assert!(Features::from_user(&s).on(Feature::Collaboration));
    }

    #[test]
    fn non_boolean_switch_warns_once_per_key() {
        let (_d, s) = settings_with(r#"{"ferrum.features.collaboration": "false", "ferrum.features.remote": 0, "ferrum.features.vault": null}"#);
        assert_eq!(invalid_keys(s.user_layer()), vec!["ferrum.features.collaboration", "ferrum.features.vault", "ferrum.features.remote"]);
        assert_eq!(Features::from_user(&s), Features::all());
        // reading again is allowed to find the same keys invalid; only the log call is guarded
        assert_eq!(Features::from_user(&s), Features::all());
    }

    #[test]
    fn agent_enabled_false_turns_agents_off() {
        let (_d, s) = settings_with(r#"{"ferrum.agent.enabled": false}"#);
        assert!(!Features::from_user(&s).on(Feature::Agents));
    }

    #[test]
    fn agent_flag_notice_only_when_agents_are_off() {
        assert!(agent_flag_notice(Features::all().with(Feature::Agents, false), true));
        assert!(!agent_flag_notice(Features::all().with(Feature::Agents, false), false));
        assert!(!agent_flag_notice(Features::all(), true));
    }

    #[test]
    fn refuse_cli_names_the_feature() {
        let f = Features::all().with(Feature::Collaboration, false).with(Feature::Remote, false);
        assert_eq!(refuse_cli(f, &CliFlags { join: true, remote: false }).as_deref(), Some(Feature::Collaboration.off_text()));
        assert_eq!(refuse_cli(f, &CliFlags { join: false, remote: true }).as_deref(), Some(Feature::Remote.off_text()));
        assert_eq!(refuse_cli(f, &CliFlags::default()), None);
        assert_eq!(refuse_cli(Features::all(), &CliFlags { join: true, remote: true }), None);
    }

    #[test]
    fn ids_settings_and_titles_agree() {
        for f in Feature::ALL {
            assert_eq!(Feature::from_id(f.id()), Some(f));
            assert_eq!(f.setting(), format!("ferrum.features.{}", f.id()));
            assert!(f.off_text().starts_with(f.title()));
        }
        assert_eq!(Feature::Vault.id(), "vault");
        assert_eq!(Feature::Vault.title(), "Vault");
        assert_eq!(Feature::Vault.context_key(), "ferrum.feature.vault");
        assert!(Feature::from_id("connections").is_none());
        let f = Features::all().with(Feature::Remote, false);
        assert!(!f.on(Feature::Remote) && f.on(Feature::Vault));
    }

    // ---- Terminal agents: a feature of its own that needs Agents

    #[test]
    fn terminal_agents_is_the_second_of_six_features() {
        assert_eq!(Feature::ALL, [Feature::Agents, Feature::TerminalAgents, Feature::Collaboration, Feature::Vault, Feature::Remote, Feature::LanguageServers]);
        let ids: std::collections::HashSet<&str> = Feature::ALL.iter().map(|f| f.id()).collect();
        assert_eq!(ids.len(), 6, "ids are unique");
        assert_eq!(Feature::from_id("terminalAgents"), Some(Feature::TerminalAgents));
        let t = Feature::TerminalAgents;
        assert_eq!((t.setting(), t.title(), t.context_key()), ("ferrum.features.terminalAgents", "Terminal agents", "ferrum.feature.terminalAgents"));
        assert_eq!(t.off_text(), "Terminal agents is turned off. Turn it on in the Extensions view, Built-in section.");
        assert_eq!(Features::all(), Features::none().with(Feature::Agents, true).with(t, true).with(Feature::Collaboration, true).with(Feature::Vault, true).with(Feature::Remote, true).with(Feature::LanguageServers, true));
    }

    #[test]
    fn terminal_agents_needs_agents_and_nothing_else_needs_anything() {
        for f in Feature::ALL {
            assert_eq!(f.needs(), (f == Feature::TerminalAgents).then_some(Feature::Agents), "{f:?}");
        }
        assert_eq!(TERMINAL_AGENTS_NEED_AGENTS, "Terminal agents needs Agents. Turn on Agents first.");
    }

    #[test]
    fn agents_off_turns_terminal_agents_off_in_effect_and_keeps_its_own_switch() {
        let (_d, s) = settings_with(r#"{"ferrum.features.agents": false}"#);
        assert!(!Features::from_user(&s).on(Feature::TerminalAgents), "in effect: off");
        assert!(Features::own(&s).on(Feature::TerminalAgents), "its own switch: on");
        assert!(!terminal_agents_in(Features::from_user(&s)));
        // the other features are their own
        for f in [Feature::Collaboration, Feature::Vault, Feature::Remote, Feature::LanguageServers] {
            assert!(Features::from_user(&s).on(f), "{f:?}");
        }
        // its own switch off too: both say off
        let (_d, s) = settings_with(r#"{"ferrum.features.agents": false, "ferrum.features.terminalAgents": false}"#);
        assert!(!Features::from_user(&s).on(Feature::TerminalAgents) && !Features::own(&s).on(Feature::TerminalAgents));
    }

    #[test]
    fn agent_enabled_false_turns_terminal_agents_off_in_effect_too() {
        let (_d, s) = settings_with(r#"{"ferrum.agent.enabled": false}"#);
        assert!(!Features::from_user(&s).on(Feature::TerminalAgents));
        assert!(Features::own(&s).on(Feature::TerminalAgents));
        // the one question every terminal-agent path asks, on a hand-built state: both switches
        assert!(!terminal_agents_in(Features::own(&s)), "Agents off by the older key: no terminal agent");
        assert!(!terminal_agents_in(Features::all().with(Feature::Agents, false)));
        assert!(!terminal_agents_in(Features::all().with(Feature::TerminalAgents, false)));
        assert!(terminal_agents_in(Features::all()));
    }

    #[test]
    fn its_own_switch_off_leaves_agents_on() {
        let (_d, s) = settings_with(r#"{"ferrum.features.terminalAgents": false}"#);
        let f = Features::from_user(&s);
        assert!(!f.on(Feature::TerminalAgents));
        assert_eq!(f, Features::all().with(Feature::TerminalAgents, false), "every other feature on");
        assert_eq!(Features::own(&s), f);
    }

    #[test]
    fn an_absent_key_means_on_and_a_non_boolean_keeps_the_default_with_one_warning() {
        let (_d, s) = settings_with("{}");
        assert!(Features::from_user(&s).on(Feature::TerminalAgents));
        for v in [r#""yes""#, "1", "null", "[true]"] {
            let (_d, s) = settings_with(&format!(r#"{{"ferrum.features.terminalAgents": {v}}}"#));
            assert!(Features::from_user(&s).on(Feature::TerminalAgents), "{v}");
            assert_eq!(invalid_keys(s.user_layer()), vec!["ferrum.features.terminalAgents"], "{v}");
        }
    }

    #[test]
    fn a_workspace_file_cannot_switch_terminal_agents() {
        let (_d, s) = settings_with_ws("{}", r#"{"ferrum.features.terminalAgents": false}"#);
        assert!(Features::from_user(&s).on(Feature::TerminalAgents) && Features::own(&s).on(Feature::TerminalAgents));
        let (_d, s) = settings_with_ws(r#"{"ferrum.features.terminalAgents": false}"#, r#"{"ferrum.features.terminalAgents": true}"#);
        assert!(!Features::from_user(&s).on(Feature::TerminalAgents) && !Features::own(&s).on(Feature::TerminalAgents), "the user layer decides");
    }

    /// A packager may change this default: then this test changes on purpose (one line here, one in
    /// `default_choice`, one property in the .wxs).
    #[test]
    fn the_default_choice_has_terminal_agents_on_and_collaboration_off() {
        let d = default_choice();
        assert!(d.on(Feature::TerminalAgents));
        assert!(!d.on(Feature::Collaboration));
        assert!(d.on(Feature::Agents));
    }

    #[test]
    fn the_installers_marker_decides_the_first_run_tick() {
        let without = install_with(&["agents"]);
        let f = first_run_defaults(without.path());
        assert!(f.on(Feature::Agents) && !f.on(Feature::TerminalAgents), "no marker: unticked");
        let with = install_with(&["agents", "terminalAgents"]);
        assert!(first_run_defaults(with.path()).on(Feature::TerminalAgents), "the marker: ticked");
        let none = tempfile::tempdir().unwrap();
        assert_eq!(first_run_defaults(none.path()), default_choice(), "no `installed`: the default choice");
    }

    #[test]
    fn the_first_start_writes_six_keys() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Settings::load(d.path().join("cfg/settings.json"), None);
        assert!(write_defaults(&mut s, true, default_choice()).unwrap());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(d.path().join("cfg/settings.json")).unwrap()).unwrap();
        assert_eq!(v.as_object().unwrap().len(), if VAULT_SWITCH_BUILT { 6 } else { 5 }, "{v}");
        assert_eq!(v["ferrum.features.terminalAgents"], json!(true));
    }
}

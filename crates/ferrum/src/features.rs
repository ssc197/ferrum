//! The five built-in features that can be switched off
//! Agents, Collaboration, Vault, Remote development and Language servers.
//!
//! The switches are user settings (`ferrum.features.<id>`), read from the user layer only: a
//! workspace or folder setting can never turn a feature on or off. [`Features::from_user`]
//! reads the settings already in memory; it never touches the disk. This module only holds the
//! switches and reads them: the places that obey them come in later tasks.

use crate::workbench::Workbench;
use ferrum_workspace::Settings;
use ferrum_workspace::settings::lookup;
use serde_json::{Map, Value, json};
use std::sync::Once;

/// Whether the Vault switch exists in the app yet. The Vault feature lives on the
/// connections-c3 branch, which is not merged here. While this is `false`, the Extensions view
/// shows no Vault row, the first-run step no Vault checkbox, and no `ferrum.features.vault`
pub const VAULT_SWITCH_BUILT: bool = false;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Feature {
    Agents,
    Collaboration,
    Vault,
    Remote,
    LanguageServers,
}

impl Feature {
    pub const ALL: [Feature; 5] = [Feature::Agents, Feature::Collaboration, Feature::Vault, Feature::Remote, Feature::LanguageServers];

    fn index(self) -> usize {
        self as usize
    }

    pub fn id(self) -> &'static str {
        match self {
            Feature::Agents => "agents",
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
            Feature::Collaboration => "ferrum.features.collaboration",
            Feature::Vault => "ferrum.features.vault",
            Feature::Remote => "ferrum.features.remote",
            Feature::LanguageServers => "ferrum.features.languageServers",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Feature::Agents => "Agents",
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
            Feature::Collaboration => "ferrum.feature.collaboration",
            Feature::Vault => "ferrum.feature.vault",
            Feature::Remote => "ferrum.feature.remote",
            Feature::LanguageServers => "ferrum.feature.languageServers",
        }
    }

    /// What is shown where a turned-off feature was asked for. The Extensions view arrives
    /// Until then the sentence names a view that does not exist yet (an accepted
    /// interim).
    pub fn off_text(self) -> &'static str {
        match self {
            Feature::Agents => "Agents is turned off. Turn it on in the Extensions view, Built-in section.",
            Feature::Collaboration => "Collaboration is turned off. Turn it on in the Extensions view, Built-in section.",
            Feature::Vault => "Vault is turned off. Turn it on in the Extensions view, Built-in section.",
            Feature::Remote => "Remote development is turned off. Turn it on in the Extensions view, Built-in section.",
            Feature::LanguageServers => "Language servers is turned off. Turn it on in the Extensions view, Built-in section.",
        }
    }

    pub fn from_id(id: &str) -> Option<Feature> {
        Feature::ALL.into_iter().find(|f| f.id() == id)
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
    /// from disk). A value that is not a boolean is invalid: the feature keeps its default
    /// state (on) and one warning per key per process is logged. Agents is also off while
    /// `ferrum.agent.enabled` is `false`.
    pub fn from_user(s: &Settings) -> Features {
        let user = s.user_layer();
        let mut out = Features::all();
        for f in Feature::ALL {
            if let Some(Value::Bool(b)) = lookup(user, f.setting()) {
                out = out.with(f, b);
            }
        }
        if lookup(user, "ferrum.agent.enabled") == Some(Value::Bool(false)) {
            out = out.with(Feature::Agents, false);
        }
        warn_invalid(user);
        out
    }
}

/// Whether this process started with neither a user `settings.json` nor a state store file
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
    let _ = FIRST_START.set(first_start_in(&ferrum_workspace::settings::config_dir()));
    Features::from_user(&Settings::load_default(None))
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
    static WARNED: [Once; 5] = [Once::new(), Once::new(), Once::new(), Once::new(), Once::new()];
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
/// installed at all: no view, extension, decoration, subscription or command. The switches
/// are read once at start-up, so a feature that is off stays uninstalled until a later task
/// installs it live.
pub fn install(wb: &mut Workbench, f: Feature) {
    if !wb.features.on(f) || wb.features_installed.on(f) {
        return;
    }
    wb.features_installed = wb.features_installed.with(f, true);
    wb.commands.begin_feature(f);
    wb.installing = Some(f);
    match f {
        Feature::Agents => crate::agent::install(wb),
        // The Collaboration commands are registered, tagged, with the built-in ones.
        Feature::Collaboration => {}
        // Not built in this tree yet.
        Feature::Vault => {}
        Feature::Remote => crate::host::ui::register(wb),
        Feature::LanguageServers => crate::lsp::install(wb),
    }
    wb.installing = None;
    wb.commands.end_feature();
}

/// Scripted tests only: `workbench.test.featureEntry {"feature": "<id>", "entry": "<name>"}` calls
/// a feature's entry point directly, bypassing the command table (which hides a switched-off
/// feature's commands), to prove that the entry point itself refuses. `"switchOff": true` first
/// turns the feature off in this window, in `wb.features` and in the command table's copy (what a
/// live switch will do to both; it installs or removes nothing). Entries, per feature:
/// collaboration `start` (default), `join` (`"link"`), `copyLinkSsh`, `begin`, `retry`;
/// agents `detect`, `start`, `probe` (the guard's starters, history, `@` search, customize),
/// `spawnWindow`, `routine:<register|unregister|run|timer|cloud>` (`"id"`, `"routine"`);
/// remote `reconnect`, `taskExited` (a finished ssh sign-in), `taskExitedOther` (an unrelated
/// task), `menu` (the remote menu), `failedNotice`, `resume`, `startSignIn`, `listing`, `distroList`, `listDistros`; languageServers
/// `install`, `stopAll`. The refusals are listed in `/featuresRefused` of the dump.
pub fn register_test_entry(wb: &mut Workbench) {
    use crate::commands::Command;
    wb.commands.register(
        Command::new("workbench.test.featureEntry", "Feature Entry Point (test)", |wb, cx, a| {
            let Some(f) = a.get("feature").and_then(Value::as_str).and_then(Feature::from_id) else { return };
            if a.get("switchOff").and_then(Value::as_bool).unwrap_or(false) {
                wb.features = wb.features.with(f, false);
                wb.commands.set_features(wb.features);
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
                        "probe" => {
                            crate::agent::guard::entry_probe(wb);
                            crate::agent::history::entry_probe(wb);
                            crate::agent::chat::at_files::entry_probe(wb);
                            crate::agent::customize::entry_probe(wb);
                        }
                        "spawnWindow" => crate::agent_mode::nav::spawn_window(wb, vec!["--ide".into()]),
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
                (Feature::Vault, _) => {}
            }
        })
        .test_only(),
    );
}

/// `/features` of the state dump: `{"<id>": {"on", "commands", "registered"}}`: `registered`
/// is what the feature put in the registry, `commands` how many of them are found now.
pub fn dump(wb: &Workbench) -> Value {
    let mut m = Map::new();
    for f in Feature::ALL {
        let (registered, commands) = wb.commands.counts(f);
        m.insert(f.id().to_string(), json!({"on": wb.features.on(f), "commands": commands, "registered": registered}));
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
}

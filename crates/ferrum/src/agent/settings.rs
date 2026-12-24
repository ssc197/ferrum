//! Agent settings: read from the USER settings layer only (`ferrum.agent.*`). A workspace
//! (trusted or not) can neither configure, enable nor pre-approve anything: every key
//! below is also in `trust::is_restricted_key`, and this module never looks at the
//! workspace layer at all.

use ferrum_agent::policy::PolicyConfig;
use ferrum_workspace::Settings;
use ferrum_workspace::settings::lookup;
use serde_json::{Value, json};

/// The keys (documented in the crate README); all user-only.
pub const KEYS: &[&str] = &[
    "ferrum.agent.enabled",
    "ferrum.agent.defaultAgent",
    "ferrum.agent.addedAgents",
    "ferrum.agent.agents",
    "ferrum.agent.terminal.autoApprove",
    "ferrum.agent.sensitivePaths",
    "ferrum.agent.customAgents",
    "ferrum.agent.terminalAgents",
    "ferrum.agent.limits",
    "ferrum.agent.allowShellCommandLines",
    "ferrum.agent.follow",
    "ferrum.agent.vendorLogos",
    "ferrum.agent.openFileTool",
    "ferrum.agent.inlineChat.agent",
    "ferrum.agent.claude",
    "ferrum.agent.claude.allowPersistentRules",
    "ferrum.agent.claude.promptSuggestions",
    "ferrum.agent.claude.defaultMode",
    "ferrum.agent.codex.defaultMode",
    "ferrum.agent.autoModeAccepted",
    "ferrum.agent.codex.transport",
    "ferrum.agent.mcp",
    "ferrum.agent.handoff.auto",
    "ferrum.agent.handoff.confirm",
];

/// How following starts in a new window (the chat header toggle changes it per window).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowDefault {
    Off,
    Side,
    Peek,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentSettings {
    pub enabled: bool,
    pub default_agent: String,
    /// The user chose an agent (`ferrum.agent.defaultAgent` is set in the user settings):
    /// until then the chat shows its welcome.
    pub default_chosen: bool,
    /// The `ferrum.agent` object of the user layer (nested form), for the readers of the nested form
    /// (`PolicyConfig::from_user_settings`, `registry::with_user_agents`) as `{"agent": ..}`.
    pub raw: Value,
    pub follow: FollowDefault,
    /// `ferrum.agent.vendorLogos` (user layer only, default true): Claude Code and Codex show
    /// their own logos; false: Ferrum's drawn marks (`mark::set_vendor_logos`).
    pub vendor_logos: bool,
    /// `ferrum.agent.openFileTool` (user layer only, default true): the built-in agents get the
    /// editor tools' `open_file` (`agent::open_file`).
    pub open_file_tool: bool,
    pub inline_agent: Option<String>,
    /// Hidden fallback (`ferrum.agent.codex.transport`): `"acp-adapter"` runs Codex through
    /// the Node ACP adapter instead of the built-in bridge (`"native"`, the default).
    pub codex_transport: Option<String>,
    /// Hidden fallback (`ferrum.agent.claude.transport`): `"acp-adapter"` runs Claude Code
    /// through the Node adapter `claude-agent-acp`; anything else = the built-in bridge.
    pub claude_transport: Option<String>,
    /// `ferrum.agent.claude.projectSettings`: load the folder's own Claude Code settings,
    /// `.mcp.json` and hooks (off by default).
    pub claude_project_settings: bool,
    /// `ferrum.agent.claude.allowPersistentRules` (user layer only, default false): keep an
    /// "Always allow" rule the CLI would save beyond the session.
    pub claude_allow_persistent_rules: bool,
    /// `ferrum.agent.claude.promptSuggestions` (user layer only, default true): Claude Code
    /// suggests a next message, shown in the empty message box.
    pub claude_prompt_suggestions: bool,
    /// `ferrum.agent.claude.defaultMode` / `ferrum.agent.codex.defaultMode` (user layer
    /// only): the mode new chats start in (`ask`, `auto-edit`, `auto`, `plan` /
    /// `read-only`, `ask`, `auto-edit`, `auto-sandboxed`; default `ask`). A per-folder
    /// override lives in user state (`modes::folder_mode`), never in workspace settings.
    pub claude_default_mode: Option<String>,
    pub codex_default_mode: Option<String>,
    /// `ferrum.agent.autoModeAccepted`: the user confirmed the one-time Auto explanation.
    pub auto_mode_accepted: bool,
    /// `ferrum.agent.handoff.auto`: `"off"` (default, `None`) or a context percentage
    /// 30-95 at which Ferrum offers (or, with `confirm` false, starts) a handoff.
    pub handoff_auto: Option<u64>,
    /// `ferrum.agent.handoff.confirm` (default true): ask before an automatic handoff.
    pub handoff_confirm: bool,
}

impl Default for AgentSettings {
    fn default() -> Self {
        AgentSettings {
            enabled: true,
            default_agent: "claude-code".into(),
            default_chosen: false,
            raw: json!({}),
            follow: FollowDefault::Off,
            vendor_logos: true,
            open_file_tool: true,
            inline_agent: None,
            codex_transport: None,
            claude_transport: None,
            claude_project_settings: false,
            claude_allow_persistent_rules: false,
            claude_prompt_suggestions: true,
            claude_default_mode: None,
            codex_default_mode: None,
            auto_mode_accepted: false,
            handoff_auto: None,
            handoff_confirm: true,
        }
    }
}

impl AgentSettings {
    /// Read from the user layer of `s` (never the workspace layer).
    pub fn from_user(s: &Settings) -> AgentSettings {
        let user = s.user_layer();
        let get = |k: &str| lookup(user, k);
        let mut out = AgentSettings::default();
        if let Some(b) = get("ferrum.agent.enabled").and_then(|v| v.as_bool()) {
            out.enabled = b;
        }
        if let Some(a) = get("ferrum.agent.defaultAgent").and_then(|v| v.as_str().map(str::to_string)).filter(|a| !a.is_empty() && a.len() <= 64) {
            out.default_agent = a;
            out.default_chosen = true;
        }
        out.follow = match get("ferrum.agent.follow").and_then(|v| v.as_str().map(str::to_string)).as_deref() {
            Some("side") => FollowDefault::Side,
            Some("peek") => FollowDefault::Peek,
            _ => FollowDefault::Off,
        };
        out.vendor_logos = get("ferrum.agent.vendorLogos").and_then(|v| v.as_bool()).unwrap_or(true);
        out.open_file_tool = get("ferrum.agent.openFileTool").and_then(|v| v.as_bool()).unwrap_or(true);
        out.inline_agent = get("ferrum.agent.inlineChat.agent").and_then(|v| v.as_str().map(str::to_string));
        out.codex_transport = get("ferrum.agent.codex.transport").and_then(|v| v.as_str().map(str::to_string));
        out.claude_transport = get("ferrum.agent.claude.transport").and_then(|v| v.as_str().map(str::to_string));
        out.claude_project_settings = get("ferrum.agent.claude.projectSettings").and_then(|v| v.as_bool()).unwrap_or(false);
        out.claude_prompt_suggestions = get("ferrum.agent.claude.promptSuggestions").and_then(|v| v.as_bool()).unwrap_or(true);
        out.claude_allow_persistent_rules = get("ferrum.agent.claude.allowPersistentRules").and_then(|v| v.as_bool()).unwrap_or(false);
        let short = |k: &str| get(k).and_then(|v| v.as_str().map(str::to_string)).filter(|v| !v.is_empty() && v.len() <= 32);
        out.claude_default_mode = short("ferrum.agent.claude.defaultMode");
        out.codex_default_mode = short("ferrum.agent.codex.defaultMode");
        out.auto_mode_accepted = get("ferrum.agent.autoModeAccepted").and_then(|v| v.as_bool()).unwrap_or(false);
        // a number 30-95 (a string number too); "off" or anything else: off
        out.handoff_auto = get("ferrum.agent.handoff.auto").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().trim_end_matches('%').parse().ok()))).filter(|n| (30..=95).contains(n));
        out.handoff_confirm = get("ferrum.agent.handoff.confirm").and_then(|v| v.as_bool()).unwrap_or(true);
        out.raw = get("ferrum.agent").unwrap_or_else(|| json!({}));
        out
    }

    /// The nested shape: `{"agent": {...}}`.
    pub fn nested(&self) -> Value {
        json!({ "agent": self.raw })
    }

    /// Per-agent `mode` override (`ferrum.agent.agents.<id>.mode`).
    pub fn mode_for(&self, id: &str) -> Option<String> {
        self.raw.get("agents").and_then(|a| a.get(id)).and_then(|a| a.get("mode")).and_then(Value::as_str).map(str::to_string)
    }

    /// The mode of new chats from the user's default-mode setting, as the agent's mode id
    /// (`None`: not set or not a mode of that agent).
    pub fn default_mode(&self, id: &str) -> Option<String> {
        let v = match id {
            "claude-code" => self.claude_default_mode.as_deref()?,
            "codex" => self.codex_default_mode.as_deref()?,
            _ => return None,
        };
        super::modes::setting_to_id(id, v).map(str::to_string)
    }

    /// Per-agent `model` (`ferrum.agent.agents.<id>.model`): a config option value.
    pub fn model_for(&self, id: &str) -> Option<String> {
        self.raw.get("agents").and_then(|a| a.get(id)).and_then(|a| a.get("model")).and_then(Value::as_str).map(str::to_string)
    }

    /// Per-agent `effort` (`ferrum.agent.agents.<id>.effort`): a value of the agent's effort
    /// option (`default` is the model's own); applied to a new or resumed chat only when the
    /// session's current model lists it.
    pub fn effort_for(&self, id: &str) -> Option<String> {
        self.raw.get("agents").and_then(|a| a.get(id)).and_then(|a| a.get("effort")).and_then(Value::as_str).filter(|e| !e.is_empty() && e.len() <= 32).map(str::to_string)
    }

    /// Policy inputs from the user layer (allowlist, sensitive paths, limits, shell lines).
    pub fn apply_policy(&self, cfg: &mut PolicyConfig) {
        cfg.from_user_settings(&self.nested());
    }

    /// Launch options of the built-in Claude Code bridge: the folder's own Claude Code
    /// configuration (`.claude/settings*.json`, `.mcp.json`) stays unloaded unless the user
    /// sets `ferrum.agent.claude.projectSettings: true`; hooks are off with it.
    pub fn claude_options(&self, id: &str) -> ferrum_agent::bridge::claude::ClaudeOptions {
        let project = self.claude_project_settings;
        let mut limits = ferrum_agent::registry::LaunchLimits::default();
        if project {
            limits.user_settings_only = false;
            limits.no_hooks = false;
        }
        ferrum_agent::bridge::claude::ClaudeOptions { limits, mode: self.mode_for(id).filter(|m| m != "auto"), model: None, allow_persistent_rules: self.claude_allow_persistent_rules, prompt_suggestions: self.claude_prompt_suggestions, mcp: Default::default(), hub: Default::default(), settings: Default::default(), instructions: Default::default() }
    }

    pub fn sensitive(&self) -> Vec<String> {
        self.raw.get("sensitivePaths").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_is_restricted_for_workspaces() {
        for k in KEYS {
            assert!(crate::trust::is_restricted_key(k), "{k} must be user-only");
        }
        assert!(crate::trust::is_restricted_key("ferrum.agent.agents.codex.mode"));
        assert!(crate::trust::is_restricted_key("ferrum.agent"));
    }

    #[test]
    fn default_modes_come_from_the_user_layer_only() {
        let dir = std::env::temp_dir().join(format!("ferrum-modes-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".vscode")).unwrap();
        let user = dir.join("user.json");
        std::fs::write(&user, r#"{"ferrum.agent.claude.defaultMode": "auto", "ferrum.agent.codex.defaultMode": "auto-sandboxed", "ferrum.agent.autoModeAccepted": true}"#).unwrap();
        // the workspace sets every key: never read
        std::fs::write(dir.join(".vscode/settings.json"), r#"{"ferrum.agent.claude.defaultMode": "plan", "ferrum.agent.codex.defaultMode": "read-only", "ferrum.agent.autoModeAccepted": false}"#).unwrap();
        let mut s = Settings::load(user.clone(), Some(&dir));
        let a = AgentSettings::from_user(&s);
        assert_eq!(a.default_mode("claude-code").as_deref(), Some("auto"));
        assert_eq!(a.default_mode("codex").as_deref(), Some("auto-sandboxed"));
        assert!(a.auto_mode_accepted);
        // the user's own `ask` maps to Claude Code's asking mode id
        std::fs::write(&user, r#"{"ferrum.agent.claude.defaultMode": "ask", "ferrum.agent.codex.defaultMode": "bogus"}"#).unwrap();
        std::fs::write(dir.join(".vscode/settings.json"), r#"{"ferrum.agent.claude.defaultMode": "auto", "ferrum.agent.autoModeAccepted": true}"#).unwrap();
        s = Settings::load(user.clone(), Some(&dir));
        let a = AgentSettings::from_user(&s);
        assert_eq!(a.default_mode("claude-code").as_deref(), Some("default"));
        assert_eq!(a.default_mode("codex"), None);
        assert!(!a.auto_mode_accepted);
        // a workspace can set none of them (restricted keys; this module never reads it)
        for k in ["ferrum.agent.claude.defaultMode", "ferrum.agent.codex.defaultMode", "ferrum.agent.autoModeAccepted", "ferrum.agent.claude.allowBypassPermissions"] {
            assert!(crate::trust::is_restricted_key(k), "{k}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vendor_logos_are_on_unless_the_user_turns_them_off() {
        let dir = std::env::temp_dir().join(format!("ferrum-logos-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".vscode")).unwrap();
        let user = dir.join("user.json");
        std::fs::write(&user, "{}").unwrap();
        assert!(AgentSettings::default().vendor_logos);
        assert!(AgentSettings::from_user(&Settings::load(user.clone(), Some(&dir))).vendor_logos);
        // a workspace cannot turn them off (or on)
        std::fs::write(dir.join(".vscode/settings.json"), r#"{"ferrum.agent.vendorLogos": false}"#).unwrap();
        assert!(AgentSettings::from_user(&Settings::load(user.clone(), Some(&dir))).vendor_logos);
        assert!(crate::trust::is_restricted_key("ferrum.agent.vendorLogos"));
        std::fs::write(&user, r#"{"ferrum.agent.vendorLogos": false}"#).unwrap();
        assert!(!AgentSettings::from_user(&Settings::load(user.clone(), Some(&dir))).vendor_logos);
        // not a boolean: the default
        std::fs::write(&user, r#"{"ferrum.agent.vendorLogos": "no"}"#).unwrap();
        assert!(AgentSettings::from_user(&Settings::load(user.clone(), Some(&dir))).vendor_logos);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_open_file_tool_is_on_unless_the_user_turns_it_off() {
        let dir = std::env::temp_dir().join(format!("ferrum-open-file-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".vscode")).unwrap();
        let user = dir.join("user.json");
        std::fs::write(&user, "{}").unwrap();
        assert!(AgentSettings::default().open_file_tool);
        assert!(AgentSettings::from_user(&Settings::load(user.clone(), Some(&dir))).open_file_tool);
        // a project's settings file cannot turn it off (or on)
        std::fs::write(dir.join(".vscode/settings.json"), r#"{"ferrum.agent.openFileTool": false}"#).unwrap();
        assert!(AgentSettings::from_user(&Settings::load(user.clone(), Some(&dir))).open_file_tool);
        assert!(crate::trust::is_restricted_key("ferrum.agent.openFileTool"));
        std::fs::write(&user, r#"{"ferrum.agent.openFileTool": false}"#).unwrap();
        assert!(!AgentSettings::from_user(&Settings::load(user.clone(), Some(&dir))).open_file_tool);
        std::fs::write(dir.join(".vscode/settings.json"), r#"{"ferrum.agent.openFileTool": true}"#).unwrap();
        assert!(!AgentSettings::from_user(&Settings::load(user.clone(), Some(&dir))).open_file_tool);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

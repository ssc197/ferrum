//! Permission modes in the app: the picker's texts, the mode new chats start in (the
//! user's default-mode setting, a per-folder override kept in USER state), the one-time
//! Auto confirmation, the mode buttons of a permission card, and which modes colour the
//! status item.
//!
//! The rule: no prompt in a mode the user did not choose. A
//! choice is an explicit pick (the picker, a card's "Allow Edits This Session" / "Switch to
//! Auto", the folder override) or the user's default-mode setting. A workspace can set
//! none of it: the settings are restricted keys read from the user layer only, and the
//! per-folder override is a file in Ferrum's own configuration folder.

use std::path::PathBuf;

use ferrum_agent::protocol::{PermissionKind, ToolKind};
use ferrum_agent::runtime::Choice;
use ferrum_gfx::Cx;
use serde_json::{Value, json};

use super::CardId;
use crate::notify::Level;
use crate::quick_input::QuickItem;
use crate::workbench::Workbench;

/// The user setting that records the one-time Auto confirmation.
pub const AUTO_ACCEPTED_KEY: &str = "ferrum.agent.autoModeAccepted";

/// Claude Code's auto mode (ACP id of the bridge).
pub const CLAUDE_AUTO: &str = "auto";

/// The picker's one-line description of a built-in agent's mode (`None`: not one of ours).
pub fn description(agent: &str, mode: &str) -> Option<&'static str> {
    use ferrum_agent::bridge::claude::launch::Mode as C;
    use ferrum_agent::bridge::codex::Mode as X;
    match agent {
        "claude-code" => C::parse(mode).filter(|m| m.id() == mode).map(C::description),
        "codex" => X::parse(mode).map(X::description),
        _ => None,
    }
}

/// What the mode pickers say about `mode` of `agent` in this window: [`description`], and for
/// Claude Code's Auto and Codex's Auto (sandboxed) while Vault is on, that Vault still asks
/// (Vault approves nothing by mode:).
pub fn description_for(wb: &Workbench, agent: &str, mode: &str) -> Option<String> {
    let d = description(agent, mode)?;
    let auto = matches!((agent, mode), ("claude-code", CLAUDE_AUTO) | ("codex", "auto-sandboxed"));
    if auto && wb.features.on(crate::features::Feature::Vault) {
        return Some(format!("{d}{VAULT_STILL_ASKS}"));
    }
    Some(d.to_string())
}

/// Added to an Auto mode's description while Vault is on.
pub const VAULT_STILL_ASKS: &str = " Vault still asks before every change.";

/// A default-mode setting value (the user's words) as the agent's mode id.
pub fn setting_to_id(agent: &str, value: &str) -> Option<&'static str> {
    match (agent, value) {
        ("claude-code", "ask" | "default" | "manual") => Some("default"),
        ("claude-code", "auto-edit" | "acceptEdits") => Some("acceptEdits"),
        ("claude-code", "auto") => Some(CLAUDE_AUTO),
        ("claude-code", "plan") => Some("plan"),
        ("codex", "manual") => Some(ferrum_agent::bridge::codex::Mode::Ask.id()),
        ("codex", "read-only" | "ask" | "auto-edit" | "auto-sandboxed") => ferrum_agent::bridge::codex::Mode::parse(value).map(|m| m.id()),
        _ => None,
    }
}

/// The asking mode and the auto-edit mode of a built-in agent.
fn ask_id(agent: &str) -> Option<&'static str> {
    match agent {
        "claude-code" => Some("default"),
        "codex" => Some("ask"),
        _ => None,
    }
}
fn auto_edit_id(agent: &str) -> Option<&'static str> {
    match agent {
        "claude-code" => Some("acceptEdits"),
        "codex" => Some("auto-edit"),
        _ => None,
    }
}

/// The modes of a built-in agent for the folder-default picker: (id, name).
fn known_modes(agent: &str) -> Vec<(&'static str, &'static str)> {
    match agent {
        "claude-code" => ferrum_agent::bridge::claude::launch::Mode::ALL.iter().map(|m| (m.id(), m.name())).collect(),
        "codex" => ferrum_agent::bridge::codex::MODES.iter().map(|m| (m.id(), m.name())).collect(),
        _ => Vec::new(),
    }
}

/// Does choosing `mode` of `agent` need the one-time Auto confirmation?
pub fn needs_auto_confirmation(agent: &str, mode: &str) -> bool {
    agent == "claude-code" && mode == CLAUDE_AUTO
}

// ---------------------------------------------------------------- the start mode

fn modes_file() -> PathBuf {
    ferrum_workspace::settings::config_dir().join("agent-modes.json")
}

fn read_modes() -> Value {
    let policy = ferrum_workspace::safe_read::ReadPolicy { max_bytes: 1 << 20, symlinks: ferrum_workspace::safe_read::Symlinks::Refuse };
    ferrum_workspace::safe_read::read_to_string(&modes_file(), &policy).ok().and_then(|t| serde_json::from_str(&t).ok()).filter(Value::is_object).unwrap_or_else(|| json!({}))
}

fn folder_key(wb: &Workbench) -> Option<String> {
    // a scratch folder has no per-folder override (each chat has its own folder)
    if wb.trust.scratch {
        return None;
    }
    super::root(wb).map(|r| super::guard::decision_name(wb, &r))
}

/// The folder's identity (device and inode of its root; a remote host's: the inode the server
/// reported): a folder override is bound to it, so a different folder later at the same path
/// does not inherit it. `None`: not known (no override applies, none is stored).
fn folder_identity(wb: &Workbench) -> Option<String> {
    let root = super::root(wb)?;
    if super::hostfs::folder_is_remote(wb) {
        let ident = super::hostfs::remote(wb).and_then(|r| r.facts.get(&root)).and_then(|f| f.ident);
        let id = super::hostfs::stamp(wb, &root).map(|s| remote_identity(s.ino, ident));
        if id.is_none()
            && let Some(r) = super::hostfs::remote(wb)
        {
            r.want(std::slice::from_ref(&root));
        }
        return id;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // with its creation time where the file system has one (inode numbers are reused)
        std::fs::metadata(&root).ok().map(|m| {
            let born = m.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
            format!("{}:{}:{born}", m.dev(), m.ino())
        })
    }
    #[cfg(not(unix))]
    {
        super::hostfs::stamp(wb, &root).map(|s| format!("ino:{}", s.ino))
    }
}

/// A remote folder's identity: its inode with the device and creation time the server
/// reported (`ident`; the inode alone could be reused by another folder at
/// the same path). An older server reports neither: `ino:<n>` (never equal to the full form,
/// so an override stored under one is not taken for the other).
fn remote_identity(ino: u64, ident: Option<(u64, i64)>) -> String {
    match ident {
        Some((dev, born)) => format!("{dev}:{ino}:{born}"),
        None => format!("ino:{ino}"),
    }
}

#[cfg(test)]
mod identity_tests {
    /// A remote folder whose inode number is reused by another folder (same
    /// path, recreated) is another folder: its Auto default does not carry over.
    #[test]
    fn a_reused_inode_is_another_remote_folder() {
        let a = super::remote_identity(42, Some((2049, 1_700_000_000_000_000_000)));
        let b = super::remote_identity(42, Some((2049, 1_800_000_000_000_000_000)));
        let c = super::remote_identity(42, Some((2050, 1_700_000_000_000_000_000)));
        assert_ne!(a, b, "same inode, another creation time");
        assert_ne!(a, c, "same inode, another device");
        assert_eq!(a, super::remote_identity(42, Some((2049, 1_700_000_000_000_000_000))));
        // an older server (no device / creation time): never the identity of a newer one's
        assert_ne!(super::remote_identity(42, None), a);
    }
}

/// The per-folder override of the start mode (user state, never workspace settings), only
/// while the folder is the one it was set for.
pub fn folder_mode(wb: &Workbench, agent: &str) -> Option<String> {
    let key = folder_key(wb)?;
    let v = read_modes();
    let entry = v.get("folders")?.get(&key)?;
    if entry.get("_id").and_then(Value::as_str) != Some(folder_identity(wb)?.as_str()) {
        return None;
    }
    let m = entry.get(agent)?.as_str()?;
    known_modes(agent).iter().any(|(id, _)| *id == m).then(|| m.to_string())
}

/// Set (`Some`) or clear the folder override.
pub fn set_folder_mode(wb: &mut Workbench, agent: &str, mode: Option<&str>) -> std::io::Result<()> {
    // a remote folder whose identity the server has not reported yet: asked for (ensuring
    // the window's agent host), stored when it arrives (`store_pending`)
    if super::hostfs::folder_is_remote(wb)
        && folder_identity(wb).is_none()
        && let (Some(r), Some(root)) = (super::ensure_remote(wb), super::root(wb))
    {
        r.want(std::slice::from_ref(&root));
        wb.agent.pending_folder_modes.retain(|(a, _)| a != agent);
        wb.agent.pending_folder_modes.push((agent.to_string(), mode.map(str::to_string)));
        return Ok(());
    }
    store_folder_mode(wb, agent, mode)
}

/// The folder modes waiting for the remote folder's identity (on every wake of the agent
/// state; nothing to do while none waits).
pub fn store_pending(wb: &mut Workbench) {
    if wb.agent.pending_folder_modes.is_empty() || folder_identity(wb).is_none() {
        return;
    }
    for (agent, mode) in std::mem::take(&mut wb.agent.pending_folder_modes) {
        if let Err(e) = store_folder_mode(wb, &agent, mode.as_deref()) {
            wb.notify(Level::Warning, &format!("The folder's default mode could not be saved ({e})."));
        }
    }
}

fn store_folder_mode(wb: &Workbench, agent: &str, mode: Option<&str>) -> std::io::Result<()> {
    let Some(key) = folder_key(wb) else { return Ok(()) };
    let mut v = read_modes();
    if !v.get("folders").is_some_and(Value::is_object) {
        v["folders"] = json!({});
    }
    let Some(id) = folder_identity(wb) else { return Err(std::io::Error::other("the folder's identity is not known yet")) };
    // another folder at this path before: its choices do not carry over
    if !v["folders"].get(&key).is_some_and(Value::is_object) || v["folders"][&key].get("_id").and_then(Value::as_str) != Some(id.as_str()) {
        v["folders"][&key] = json!({});
    }
    v["folders"][&key]["_id"] = json!(id);
    match mode {
        Some(m) => v["folders"][&key][agent] = json!(m),
        None => {
            if let Some(o) = v["folders"][&key].as_object_mut() {
                o.remove(agent);
            }
        }
    }
    let f = modes_file();
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d)?;
    }
    // only this user can read it (written privately, then renamed into place)
    let tmp = f.with_extension("json.tmp");
    let _ = std::fs::remove_file(&tmp);
    {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        let mut file = o.open(&tmp)?;
        file.write_all(serde_json::to_string_pretty(&v).unwrap_or_default().as_bytes())?;
    }
    std::fs::rename(&tmp, &f)
}

/// The mode a new chat of `agent` starts in: the folder override, else the user's
/// default-mode setting, else the per-agent `mode` setting, else the agent's own asking
/// mode. Inline sessions (Ctrl+I) never use it: they take the most restrictive mode.
pub fn start_mode(wb: &Workbench, agent: &str) -> Option<String> {
    folder_mode(wb, agent)
        .or_else(|| wb.agent.settings.default_mode(agent))
        .or_else(|| wb.agent.settings.mode_for(agent))
        .or_else(|| wb.agent.entry(agent).and_then(|e| e.quirks.preferred_mode.clone()))
}

/// Does `mode` of `agent` act without asking about some actions (status item colour)?
pub fn acts_without_asking(wb: &Workbench, agent: &str, mode: &str) -> bool {
    wb.agent.entry(agent).is_some_and(|e| e.quirks.unattended_modes.iter().any(|m| m == mode))
}

// ---------------------------------------------------------------- the Auto confirmation

/// The confirmation's message and detail (also and the tests).
pub const AUTO_MESSAGE: &str = "Use Claude Code's auto mode?";
pub const AUTO_DETAIL: &str = "In Auto, Claude Code's own safety check decides: what it judges safe runs WITHOUT asking you (edits and commands included). What it does not judge safe still asks you here with a card, or is refused by Claude Code. Ferrum does not make that judgement and cannot tell in advance what will run.\n\nReview still lists every change in this folder and lets you revert it; Stop interrupts Claude Code at any time. Commands that already ran cannot be undone.\n\nUse Auto only in folders you trust. Ferrum remembers this answer (user setting ferrum.agent.autoModeAccepted); you can switch back to Manual in the mode picker at any time.";
pub const AUTO_BUTTONS: [&str; 2] = ["Use Auto Mode", "Cancel"];

/// Run `then` once the user has accepted Auto: at once when accepted before, else after the
/// one-time confirmation (Cancel, the default, runs nothing). "Use Auto Mode" needs a
/// deliberate focus move after the dialog's input guard (or a click).
pub fn confirm_auto(wb: &mut Workbench, then: impl FnOnce(&mut Workbench, &mut Cx) + 'static, cx: &mut Cx) {
    if wb.agent.settings.auto_mode_accepted {
        return then(wb, cx);
    }
    let m = crate::modal::Modal::new(AUTO_MESSAGE, AUTO_DETAIL, &AUTO_BUTTONS, 1, move |wb, cx, choice| {
        if choice != 0 {
            return;
        }
        if let Err(e) = wb.settings.set_user(AUTO_ACCEPTED_KEY, json!(true)) {
            wb.notify(Level::Warning, &format!("Your answer could not be saved to your settings ({e:#}); Ferrum asks again next time."));
        }
        super::reload_settings(wb);
        // this window counts it as accepted even when the file could not be written
        wb.agent.settings.auto_mode_accepted = true;
        then(wb, cx);
    })
    .with_tag("agent-auto-mode");
    wb.show_modal(m);
}

/// Switch the selected chat of `agent` to `mode` on the user's choice (the picker): Auto
/// through the one-time confirmation. A held message is released once the agent confirms.
pub fn choose(wb: &mut Workbench, cx: &mut Cx, agent: &str, session: &str, mode: &str) {
    let confirm = needs_auto_confirmation(agent, mode);
    let (agent, session, mode) = (agent.to_string(), session.to_string(), mode.to_string());
    let apply = move |wb: &mut Workbench, _cx: &mut Cx| {
        if wb.agent.conns.get(&agent).and_then(|c| c.session.as_deref()) != Some(session.as_str()) {
            return; // the chat changed while the dialog was up
        }
        if let Some(c) = wb.agent.conns.get_mut(&agent)
            && c.held.is_some()
        {
            c.release_held = Some(mode.clone());
        }
        super::with_rt(wb, &agent, |rt, _| rt.set_mode(&session, &mode));
        wb.agent.chat_dirty = true;
    };
    if confirm {
        confirm_auto(wb, apply, cx);
    } else {
        apply(wb, cx);
    }
}

/// The command (`agent.setFolderDefaultMode`); `{"mode": id}` (or `""`: the user's
/// default) sets it without the picker (scripts), Auto still through the confirmation.
pub fn pick_folder_default_cmd(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let Some(mode) = a.get("mode").and_then(Value::as_str).map(str::to_string) else { return pick_folder_default(wb, cx) };
    let agent = wb.agent.selected.clone();
    if !mode.is_empty() && !known_modes(&agent).iter().any(|(i, _)| *i == mode) {
        return;
    }
    let confirm = needs_auto_confirmation(&agent, &mode);
    let store = move |wb: &mut Workbench, _cx: &mut Cx| {
        if let Err(e) = set_folder_mode(wb, &agent, (!mode.is_empty()).then_some(mode.as_str())) {
            wb.notify(Level::Warning, &format!("The folder's default mode could not be saved ({e})."));
        }
    };
    if confirm {
        confirm_auto(wb, store, cx);
    } else {
        store(wb, cx);
    }
}

/// `Agent: Set Default Mode for This Folder...`: the folder override (user state).
pub fn pick_folder_default(wb: &mut Workbench, _cx: &mut Cx) {
    let agent = wb.agent.selected.clone();
    let modes = known_modes(&agent);
    if modes.is_empty() || folder_key(wb).is_none() {
        wb.notify(Level::Info, "A default mode per folder is available for Claude Code and Codex in an open folder.");
        return;
    }
    let current = folder_mode(wb, &agent);
    let user = wb.agent.settings.default_mode(&agent).or_else(|| wb.agent.settings.mode_for(&agent)).unwrap_or_else(|| ask_id(&agent).unwrap_or("").to_string());
    let user_name = modes.iter().find(|(i, _)| *i == user).map(|(_, n)| *n).unwrap_or("Manual");
    let mut items = vec![QuickItem {
        label: "Use My Default".into(),
        description: format!("{user_name} (user setting)"),
        detail: if current.is_none() { "current".into() } else { String::new() },
        id: String::new(),
        ..Default::default()
    }];
    for (id, name) in &modes {
        items.push(QuickItem {
            label: (*name).into(),
            description: description_for(wb, &agent, id).unwrap_or_default(),
            detail: if current.as_deref() == Some(*id) { "current".into() } else { String::new() },
            id: (*id).into(),
            ..Default::default()
        });
    }
    let name = wb.agent.display_name(&agent);
    crate::quick_input::open_pick(wb, &format!("The mode new {name} chats start in, in this folder"), items, move |wb, cx, it| {
        let mode = it.id.clone();
        let confirm = needs_auto_confirmation(&agent, &mode);
        let store = move |wb: &mut Workbench, _cx: &mut Cx| {
            let m = (!mode.is_empty()).then_some(mode.as_str());
            if let Err(e) = set_folder_mode(wb, &agent, m) {
                wb.notify(Level::Warning, &format!("The folder's default mode could not be saved ({e})."));
            }
            wb.agent.chat_dirty = true;
        };
        if confirm {
            confirm_auto(wb, store, cx);
        } else {
            store(wb, cx);
        }
    });
}

// ---------------------------------------------------------------- card buttons

/// A permission card's mode button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CardMode {
    /// Allow this edit once and switch this chat to Auto-edit.
    AllowEdits,
    /// Allow this request once and switch this chat to Claude Code's Auto.
    SwitchToAuto,
}

impl CardMode {
    pub fn label(self) -> &'static str {
        match self {
            CardMode::AllowEdits => "Allow Edits This Session",
            CardMode::SwitchToAuto => "Switch to Auto",
        }
    }
}

/// The allow-once option of a card (its identity), if it has one.
fn allow_once(p: &ferrum_agent::runtime::PermissionPrompt) -> Option<Choice> {
    p.options.iter().map(|o| o.choice.clone()).find(|c| matches!(c, Choice::AllowOnce | Choice::Agent { kind: PermissionKind::AllowOnce, .. }))
}

/// The mode buttons a card offers (after its own options): "Allow Edits This Session" for
/// an edit while the chat is in its asking mode, "Switch to Auto" (Claude Code, where its
/// CLI offers Auto) unless already in Auto. Never on a dangerous request (like "Always
/// Allow"), a question, or a card without an allow-once option.
pub fn card_modes(wb: &Workbench, c: &super::Card) -> Vec<CardMode> {
    let p = &c.prompt;
    if p.dangerous || !p.questions.is_empty() || allow_once(p).is_none() || c.answer.is_some() {
        return Vec::new();
    }
    let Some(sess) = wb.agent.rt(&c.conn).and_then(|rt| rt.session(&c.session)) else { return Vec::new() };
    let mode = sess.mode.as_deref();
    let mut out = Vec::new();
    let edit = !p.diff.is_empty() || p.tool_call.as_ref().and_then(|t| sess.tool_calls.get(t)).is_some_and(|t| matches!(t.kind, Some(ToolKind::Edit)));
    if let (Some(ask), Some(ae)) = (ask_id(&c.conn), auto_edit_id(&c.conn))
        && edit
        && mode == Some(ask)
        && sess.modes.iter().any(|m| m == ae)
    {
        out.push(CardMode::AllowEdits);
    }
    if c.conn == "claude-code" && mode != Some(CLAUDE_AUTO) && sess.modes.iter().any(|m| m == CLAUDE_AUTO) {
        out.push(CardMode::SwitchToAuto);
    }
    out
}

/// What the card says about its mode buttons.
pub fn card_note(modes: &[CardMode]) -> Option<String> {
    let mut parts = Vec::new();
    if modes.contains(&CardMode::AllowEdits) {
        // Ferrum cannot keep control files asking in Auto-edit (whether the CLI still
        // asks for them there is the CLI's decision, not verified): said plainly, like the
        // Always-allow label
        parts.push("\u{201c}Allow Edits This Session\u{201d} allows this edit and switches this chat to Auto-edit: later edits do not ask \u{2014} control files included (.git/hooks, .envrc, .claude/settings.json, editor tasks), unless the agent itself still asks for them; commands still ask. Review lists every change and flags control files.");
    }
    if modes.contains(&CardMode::SwitchToAuto) {
        parts.push("\u{201c}Switch to Auto\u{201d} allows this request once and switches this chat to Claude Code's auto mode: what its safety check judges safe runs without asking.");
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// A card's mode button: the chat switches mode (Auto through the one-time confirmation),
/// then this request is answered Allow Once (bound to the content the card showed).
pub fn answer_with_mode(wb: &mut Workbench, cx: &mut Cx, id: CardId, cm: CardMode) {
    let Some(card) = wb.agent.cards.get(&id).cloned() else { return };
    if card.answer.is_some() || !card_modes(wb, &card).contains(&cm) {
        return;
    }
    let Some(choice) = allow_once(&card.prompt) else { return };
    let (mode, name) = match cm {
        CardMode::AllowEdits => (auto_edit_id(&card.conn).unwrap_or_default(), "Auto-edit"),
        CardMode::SwitchToAuto => (CLAUDE_AUTO, "Auto"),
    };
    let apply = move |wb: &mut Workbench, _cx: &mut Cx| {
        // still the same, unanswered request (the dialog may have been up meanwhile)
        let Some(c) = wb.agent.cards.get(&id) else { return };
        if c.answer.is_some() || c.prompt.sig != card.prompt.sig {
            return;
        }
        super::with_rt(wb, &card.conn, |rt, _| rt.set_mode(&card.session, mode));
        super::answer(wb, id, &choice);
        if let Some(c) = wb.agent.cards.get_mut(&id)
            && c.answer.is_some()
        {
            c.answer = Some(format!("Allowed once; this chat switches to {name}"));
            c.said = Some(format!("You allowed it once and switched this chat to {name}"));
        }
        wb.agent.chat_dirty = true;
    };
    if cm == CardMode::SwitchToAuto {
        confirm_auto(wb, apply, cx);
    } else {
        apply(wb, cx);
    }
}

#[cfg(test)]
mod tests {
    /// The asking mode is "Manual": the old setting value `ask`,
    /// the new word `manual` and the ids all mean the same mode, for both agents.
    #[test]
    fn manual_and_ask_are_the_same_mode() {
        for v in ["ask", "manual", "default"] {
            assert_eq!(super::setting_to_id("claude-code", v), Some("default"), "{v}");
        }
        for v in ["ask", "manual"] {
            assert_eq!(super::setting_to_id("codex", v), Some("ask"), "{v}");
        }
        assert_eq!(ferrum_agent::bridge::claude::launch::Mode::parse("default").map(|m| m.name()), Some("Manual"));
        assert_eq!(ferrum_agent::bridge::codex::Mode::parse("ask").map(|m| m.name()), Some("Manual"));
    }
}

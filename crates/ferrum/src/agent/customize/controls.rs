//! ON / OFF, EDIT and UPDATE for every kind of agent customization section
//! 19, "Turning things on and off, editing, updating"), Extensions-view style.
//!
//! * Every switch is the user's choice in the USER settings layer (`ferrum.agent.mcp`, a
//!   restricted key: a workspace can never set it) and reaches Claude Code through Ferrum's
//!   launch (`--mcp-config`, and the `--settings` document of
//!   `ferrum_agent::customize::control`); the user's own files are not changed by a switch.
//! * Live where Claude Code offers it: MCP servers (`mcp_set_servers` with exactly the
//!   servers that are on, `mcp_reconnect`), skills and commands (`apply_flag_settings`
//!   `skillOverrides`); everything else applies from the chat's next start, which asks to
//!   confirm the folder's configuration again (the switches are in the gate's key).
//! * Hooks are never run from the view; turning one on shows exactly what it runs and when
//!   (a project's hook needs the deliberate focus move) and binds to that definition.
//! * Edits go to the place the item is defined: the CLI that owns the file (`claude mcp
//!   remove` + `add-json -`, `codex mcp remove` + `add`), or the editor's document pipeline
//!   (`.mcp.json`, settings files, skill / command / subagent frontmatter).

use super::*;
use ferrum_agent::customize::control::{self, HookAt};
use ferrum_agent::customize::disable_key;

/// What a live change carries to running Claude Code processes.
pub enum Live {
    Mcp,
    Skills,
    Reconnect(String),
}

/// Send a change to every running Claude Code chat; returns how many connections got it.
pub fn apply_live(wb: &mut Workbench, what: Live) -> usize {
    let ctx = launch_ctx(wb);
    if !ctx.trusted || ctx.claude_project_settings {
        return 0;
    }
    let Some(inv) = wb.agent.custom.inv.clone() else { return 0 };
    let (params, how) = match &what {
        Live::Mcp => {
            // never a project server the running chats did not start with (their start was
            // confirmed with the set of that moment; a new one asks at the next start)
            let mut c = ctx.clone();
            let started = wb.agent.custom.started.clone().unwrap_or_default();
            c.enabled.retain(|n, h| started.enabled.get(n) == Some(h));
            let servers = mcp::claude_launch_config(&inv, &c).and_then(|v| v.get("mcpServers").cloned()).unwrap_or_else(|| json!({}));
            (json!({"action": "mcpSetServers", "servers": servers}), "mcp_set_servers")
        }
        Live::Skills => (json!({"action": "skillOverrides", "overrides": control::live_skill_overrides(&inv, &ctx)}), "apply_flag_settings skillOverrides"),
        Live::Reconnect(n) => (json!({"action": "mcpReconnect", "name": n}), "mcp_reconnect"),
    };
    let mut n = 0;
    for c in wb.agent.conns.values_mut() {
        if !c.id.contains("claude") || c.exited.is_some() {
            continue;
        }
        if let Some(rt) = c.rt.as_mut()
            && rt.sessions().next().is_some()
        {
            rt.customize(params.clone());
            n += 1;
        }
    }
    if n > 0 {
        wb.agent.custom.live_sent += 1;
        out(OUTPUT, &format!("  applied to {n} running Claude Code connection{} now ({how})", if n == 1 { "" } else { "s" }));
    }
    n
}

pub(super) fn next_start_note(wb: &mut Workbench, what: &str) {
    // from a row's switch: the row says it (no toast)
    if let Some(k) = wb.agent.custom.progress.note_for.clone() {
        super::progress::note(wb, &k, "Applies when the agent next starts");
        return;
    }
    wb.notify(Level::Info, &format!("{what} Applies from the next start of a Claude Code chat (Ferrum asks to confirm this folder's configuration again; a running chat keeps what it has)."));
}

fn here_word(here: bool) -> &'static str {
    if here { " for this project" } else { "" }
}

/// Turn `it` on or off, everywhere (`here == false`) or for this folder only.
/// A Claude Code MCP row of the reserved name cannot be switched: nothing is stored or
/// written, the row says why.
pub(super) fn reserved_row(wb: &mut Workbench, it: &Item) -> bool {
    if it.agent != Agent::Claude || it.section != Section::Mcp || !ferrum_agent::customize::is_reserved_mcp_name(&it.name) {
        return false;
    }
    let ctx = launch_ctx(wb);
    let reason = match &wb.agent.custom.inv {
        Some(inv) => state_of(inv, it, &ctx).reason().to_string(),
        None => ferrum_agent::customize::OFF_RESERVED.to_string(),
    };
    wb.notify(Level::Info, &reason);
    true
}

pub fn switch(wb: &mut Workbench, it: &Item, on: bool, here: bool) {
    if reserved_row(wb, it) {
        return;
    }
    if !require_trust(wb) {
        return;
    }
    let key = disable_key(it);
    let verb = if on { "Enabled" } else { "Disabled" };
    match (it.agent, it.section) {
        (Agent::Codex, _) => wb.notify(Level::Info, "Ferrum passes no overrides to Codex: open its configuration (Open Configuration) and set `enabled = false` on the server to turn it off there."),
        (_, Section::Mcp) if it.scope == Scope::Project => {
            if on {
                turn_on(wb, it)
            } else {
                turn_off(wb, it)
            }
        }
        (_, Section::Mcp | Section::Skills | Section::Commands | Section::Subagents) => {
            // Enable clears both lists; Disable sets the one asked for
            let ok = if on {
                // a window without a folder has no folder list
                let _ = set_disabled(wb, &key, false, true);
                set_disabled(wb, &key, false, false)
            } else {
                set_disabled(wb, &key, true, here)
            };
            if !ok {
                return;
            }
            out(OUTPUT, &format!("{verb} `{}`{} (user setting ferrum.agent.mcp {}: {key})", it.name, here_word(here && !on), if here && !on { "folders.<this folder>.disabled" } else { "disabled" }));
            let launched = match it.section {
                Section::Mcp => "--mcp-config (the servers that are on)",
                Section::Subagents => "--settings permissions.deny Agent(<name>)",
                _ => "--settings skillOverrides.<name> = \"off\"",
            };
            out(OUTPUT, &format!("  Claude Code gets it through Ferrum's launch: {launched}"));
            let ctx = launch_ctx(wb);
            if it.scope != Scope::User && !ctx.claude_project_settings && !ctx.loads_project_skills() && it.section != Section::Mcp {
                // the item itself is on again; the folder's switch decides whether it loads
                let msg = format!(
                    "{} is a project {}: it loads once \"Load this project's skills, commands and subagents\" is on for this folder (the switch at the top of Agent Customizations). {}",
                    it.name,
                    match it.section { Section::Commands => "command", Section::Subagents => "subagent", _ => "skill" },
                    if on { "Your item is ready to load." } else { "It stays off when the switch is on." }
                );
                wb.toasts.push_keyed(
                    "agentCustomizations.projectSkills",
                    Level::Info,
                    &msg,
                    vec![crate::notify::ToastAction::new("Load This Project's Skills...", "agentCustomizations.projectSkillsOn", json!({}))],
                    false,
                );
                return;
            }
            let n = match it.section {
                Section::Mcp => apply_live(wb, Live::Mcp),
                Section::Skills | Section::Commands => apply_live(wb, Live::Skills),
                _ => 0,
            };
            if n == 0 {
                next_start_note(wb, &format!("{verb} {}{}.", it.name, here_word(here && !on)));
            } else {
                wb.notify(Level::Info, &format!("{verb} {}{}: applied to the running chats now.", it.name, here_word(here && !on)));
            }
        }
        (_, Section::Plugins) if it.marketplace => {}
        (_, Section::Plugins) => {
            if here || it.scope != Scope::User {
                let id = it.name.clone();
                if write_folder(wb, |f| {
                    if !f.get("plugins").is_some_and(Value::is_object) {
                        f["plugins"] = json!({});
                    }
                    f["plugins"][&id] = json!(on);
                }) {
                    out(OUTPUT, &format!("{verb} plugin `{id}` for this project (user setting ferrum.agent.mcp folders.<this folder>.plugins; launch: --settings enabledPlugins.{id} = {on})"));
                    next_start_note(wb, &format!("{verb} {id} for this project."));
                }
            } else {
                // Claude Code's own switch (its user settings), and this folder's override goes
                let id = it.name.clone();
                write_folder(wb, |f| {
                    if let Some(o) = f.get_mut("plugins").and_then(Value::as_object_mut) {
                        o.remove(&id);
                    }
                });
                let c = if on { Cli::PluginEnable { id: id.clone(), scope: it.scope } } else { Cli::PluginDisable { id: id.clone(), scope: it.scope } };
                cli(wb, &format!("{} {id}", if on { "Enable" } else { "Disable" }), c, None, Some(it.key()), After::Nothing);
            }
        }
        (_, Section::Hooks) => {
            if on {
                confirm_hook(wb, it.clone())
            } else {
                set_hook(wb, it, false);
            }
        }
        // the project's files: the folder's "Load this project's instructions" (all of them)
        (Agent::Claude, Section::Instructions) if it.scope != Scope::User => super::set_instructions(wb, on),
        (_, Section::Instructions) => wb.notify(
            Level::Info,
            "Claude Code has no switch for a single instruction file of your own (only --bare / --safe-mode, which turn off much more). Edit or rename the file to change what it says. The project's files load with \"Load this project's instructions\".",
        ),
    }
}

/// The inline switch: flips the item (project-side items for this folder).
/// Whether a row has the ON / OFF switch (the view draws it for these).
pub fn has_switch(it: &Item) -> bool {
    // instructions: the project's files (the folder's switch); the user's own have none
    it.agent == Agent::Claude && !it.marketplace && (it.section != Section::Instructions || (it.scope != Scope::User && !it.name.starts_with('@')))
}

/// "Turn Off All Shown" / "Turn On All Shown": every item the filter shows that has its own
/// switch and is not already that way (instructions are the folder's one switch: never in
/// bulk), after a confirmation that lists them.
pub fn set_shown(wb: &mut Workbench, on: bool, confirmed: bool) {
    let ctx = launch_ctx(wb);
    let items: Vec<Item> = super::rows(wb)
        .into_iter()
        .filter(|(it, _)| has_switch(it) && it.section != Section::Instructions && !wb.agent.custom.busy.contains_key(&it.key()))
        .filter(|(it, st)| (if it.section == Section::Hooks { control::hook_on(it, &ctx) } else { st.is_on() }) != on)
        .map(|(it, _)| it)
        .collect();
    let verb = if on { "on" } else { "off" };
    if items.is_empty() {
        wb.notify(Level::Info, &format!("Every item shown is already {verb}."));
        return;
    }
    if !confirmed {
        let n = items.len();
        let mut names: Vec<String> = items.iter().take(30).map(|i| format!("\u{2022} {} ({}, {})", i.name, i.section.title(), i.scope.name())).collect();
        if n > 30 {
            names.push(format!("\u{2026} and {} more", n - 30));
        }
        let title = format!("Turn {verb} {n} item{} shown?", if n == 1 { "" } else { "s" });
        let detail = format!("The filter \u{201c}{}\u{201d} shows them:\n{}\n\nEach can be turned back {} on its own.", wb.agent.custom.filter, names.join("\n"), if on { "off" } else { "on" });
        let label = format!("Turn {} {n}", if on { "On" } else { "Off" });
        let m = crate::modal::Modal::new(&title, &detail, &[label.as_str(), "Cancel"], 1, move |wb, _cx, choice| {
            if choice == 0 {
                set_shown(wb, on, true);
            }
        });
        wb.show_modal(m);
        return;
    }
    for it in &items {
        toggle(wb, it);
    }
    out(OUTPUT, &format!("Turned {verb} {} items shown by the filter", items.len()));
}

pub fn toggle(wb: &mut Workbench, it: &Item) {
    let Some(inv) = wb.agent.custom.inv.clone() else { return };
    if reserved_row(wb, it) {
        return;
    }
    let st = state_of(&inv, it, &launch_ctx(wb));
    let on = match it.section {
        // a hook bound to a changed definition shows Off: turning it on asks again
        Section::Hooks => !control::hook_on(it, &launch_ctx(wb)),
        Section::Plugins => !st.is_on(),
        _ => !st.is_on(),
    };
    // the switch flips at once; it stays flipped (dimmed, with a spinner) while a CLI
    // command applies it, and flips back when that fails
    let key = it.key();
    if wb.agent.custom.busy.contains_key(&key) {
        return;
    }
    wb.agent.custom.progress.optimistic.insert(key.clone(), on);
    wb.agent.custom.progress.notes.remove(&key);
    wb.agent.custom.progress.note_for = Some(key.clone());
    switch(wb, it, on, it.scope != Scope::User);
    wb.agent.custom.progress.note_for = None;
    if !wb.agent.custom.busy.contains_key(&key) {
        // applied right away (a settings write): the state itself shows it now
        wb.agent.custom.progress.optimistic.remove(&key);
    }
}

fn set_hook(wb: &mut Workbench, it: &Item, on: bool) -> bool {
    let slot = control::hook_slot(it);
    let hash = control::hook_hash_of(it);
    let ok = if it.scope == Scope::User {
        write_setting(wb, |s| {
            if !s.get("userHooks").is_some_and(Value::is_object) {
                s["userHooks"] = json!({});
            }
            if let Some(o) = s["userHooks"].as_object_mut() {
                if on {
                    o.insert(slot.clone(), json!(hash));
                } else {
                    o.remove(&slot);
                }
            }
        })
    } else {
        write_folder(wb, |f| {
            if !f.get("hooks").is_some_and(Value::is_object) {
                f["hooks"] = json!({});
            }
            if let Some(o) = f["hooks"].as_object_mut() {
                if on {
                    o.insert(slot.clone(), json!(hash));
                } else {
                    o.remove(&slot);
                }
            }
        })
    };
    if ok {
        out(OUTPUT, &format!("{} hook `{}` ({}) — definition {hash}; user setting ferrum.agent.mcp {}", if on { "Turned on" } else { "Turned off" }, it.name, it.scope.name(), if it.scope == Scope::User { "userHooks" } else { "folders.<this folder>.hooks" }));
        if let Some(inv) = wb.agent.custom.inv.clone() {
            let plan = control::hook_plan(&inv, &launch_ctx(wb));
            out(OUTPUT, &format!("  launch: {}", if plan.lift { format!("--settings without disableAllHooks; hooks passed: {}", if plan.project.is_empty() { "none (your user hooks)".into() } else { plan.project.join(", ") }) } else { "--settings {\"disableAllHooks\":true} (every hook off)".into() }));
        }
        next_start_note(wb, &format!("Hook {} turned {}.", it.name, if on { "on" } else { "off" }));
    }
    ok
}

fn hook_when(event: &str) -> &'static str {
    control::HOOK_EVENTS.iter().find(|(e, _)| *e == event).map(|(_, w)| *w).unwrap_or("on that Claude Code event")
}

/// Turning a hook on shows exactly what runs and when; a project's hook needs the
/// deliberate focus move (it comes with the repository).
pub fn confirm_hook(wb: &mut Workbench, it: Item) {
    let Some((event, matcher, hook)) = control::hook_parts(&it) else { return };
    let Some(inv) = wb.agent.custom.inv.clone() else { return };
    let mut ctx = launch_ctx(wb);
    ctx.hooks.insert(control::hook_slot(&it), control::hook_hash_of(&it));
    let plan = control::hook_plan(&inv, &ctx);
    let command = hook.get("command").or_else(|| hook.get("prompt")).and_then(Value::as_str).unwrap_or("").to_string();
    let timeout = hook.get("timeout").and_then(Value::as_u64).map(|t| format!(" (timeout {t} s)")).unwrap_or_default();
    let project = it.scope != Scope::User;
    let mut detail = format!(
        "Runs: {command}{timeout}\nWhen: {event}{} — {}\nDefined in: {} ({})\n\n",
        if matcher.is_empty() { String::new() } else { format!(" matching `{matcher}`") },
        hook_when(&event),
        it.file.display(),
        if project { "this repository: anyone who can change it decides what runs" } else { "your user settings" }
    );
    if plan.lift {
        detail.push_str(&format!("Claude Code then also runs your {} user hook{}", plan.user_total, if plan.user_total == 1 { "" } else { "s" }));
        if !plan.plugin_hooks.is_empty() {
            detail.push_str(&format!(" and the hooks of these enabled plugins: {}", plan.plugin_hooks.join(", ")));
        }
        detail.push_str(".\n");
    } else {
        detail.push_str(&format!("It runs only once all your user hooks are on ({} of {} are): Claude Code reads ~/.claude/settings.json's hooks together.\n", plan.user_on, plan.user_total));
    }
    detail.push_str("\nFerrum binds this to exactly this definition: if it changes, it is turned off and Ferrum asks again. Ferrum never runs hooks itself; Claude Code runs them in your chats from their next start.");
    let it2 = it.clone();
    let m = crate::modal::Modal::new(&format!("Turn on the {} hook {}?", if project { "project" } else { "user" }, it.name), &detail, &["Turn On", "Cancel"], 1, move |wb, _cx, c| {
        if c == 0 {
            set_hook(wb, &it2, true);
        } else {
            out(OUTPUT, &format!("Hook `{}` stays off (you chose Cancel)", it2.name));
        }
    })
    .with_tag("customize-hook");
    // the user's own hook: Turn On is safe; a project's hook needs the deliberate move
    let m = if project { m } else { m.safe(0) };
    let m = match wb.workspace.as_ref() {
        Some(ws) => m.for_folder(ws.root.clone()),
        None => m,
    };
    wb.show_modal(m);
}

/// Turn every user hook on (Claude Code reads them together), after a confirmation that
/// lists what each runs.
pub fn all_user_hooks_on(wb: &mut Workbench) {
    if !require_trust(wb) {
        return;
    }
    let Some(inv) = wb.agent.custom.inv.clone() else { return };
    let user: Vec<Item> = inv.items.iter().filter(|i| i.section == Section::Hooks && i.agent == Agent::Claude && i.scope == Scope::User).cloned().collect();
    if user.is_empty() {
        return wb.notify(Level::Info, "You have no user hooks.");
    }
    let list: Vec<String> = user.iter().map(|i| format!("• {} — {}", i.name, i.detail)).collect();
    let m = crate::modal::Modal::new("Turn on all your user hooks?", &format!("{}\n\nFrom ~/.claude/settings.json. Claude Code runs them in your chats from their next start.", list.join("\n")), &["Turn On All", "Cancel"], 1, move |wb, _cx, c| {
        if c == 0 {
            for i in &user {
                set_hook(wb, i, true);
            }
        }
    })
    .safe(0);
    wb.show_modal(m);
}

// ------------------------------------------------------------------ master switch, reset

pub fn set_project_off(wb: &mut Workbench, off: bool) {
    if wb.workspace.is_none() || !require_trust(wb) {
        return;
    }
    if write_folder(wb, |f| f["off"] = json!(off)) {
        out(OUTPUT, &format!("{} all project customizations for this folder (user setting ferrum.agent.mcp folders.<this folder>.off = {off})", if off { "Turned off" } else { "Turned on" }));
        apply_live(wb, Live::Mcp);
        next_start_note(wb, if off { "All project customizations are off for this folder." } else { "Project customizations follow your switches again." });
    }
}

pub fn reset_folder(wb: &mut Workbench, confirmed: bool) {
    let Some(k) = root_key(wb) else { return };
    if !require_trust(wb) {
        return;
    }
    if !confirmed {
        let m = crate::modal::Modal::new(
            "Reset Ferrum's choices for this folder?",
            "Every project MCP server, hook and plugin you turned on for this folder is off again, and what you turned off for this folder only is on again. Your choices for every folder (Disable) and your files are not changed.",
            &["Reset", "Cancel"],
            1,
            |wb, _cx, c| {
                if c == 0 {
                    reset_folder(wb, true);
                }
            },
        )
        .safe(0);
        wb.show_modal(m);
        return;
    }
    if write_setting(wb, |s| {
        for top in ["enabled", "folders"] {
            if let Some(o) = s.get_mut(top).and_then(Value::as_object_mut) {
                o.remove(&k);
            }
        }
    }) {
        out(OUTPUT, &format!("Reset Ferrum's choices for {k} (user setting ferrum.agent.mcp: enabled.<folder>, folders.<folder> removed)"));
        apply_live(wb, Live::Mcp);
        wb.notify(Level::Info, "Ferrum's choices for this folder are reset.");
    }
}

// ------------------------------------------------------------------ edit

/// Save the form of an edited server where it is defined (see the module rules).
pub fn save_edit(wb: &mut Workbench, f: &Form, old: &Item, how: &str) {
    let Some(old_def) = old.mcp.clone() else { return };
    let label = format!("Edit {}", old.name);
    let done_err = |wb: &mut Workbench, e: String| {
        if let Some(x) = wb.agent.custom.form.as_mut() {
            x.saving = false;
            x.error = Some(e);
        }
    };
    match (old.agent, old.scope) {
        (Agent::Claude, Scope::User | Scope::Local) | (Agent::Codex, Scope::User) => {
            if old.agent == Agent::Codex {
                let shown = ["command", "args", "env", "url", "type", "bearer_token_env_var"];
                let extra: Vec<String> = f.def.value.as_object().map(|o| o.keys().filter(|k| !shown.contains(&k.as_str())).cloned().collect()).unwrap_or_default();
                if !extra.is_empty() {
                    return done_err(wb, format!("This Codex server has settings `codex mcp add` cannot write back ({}). Open Configuration and edit config.toml instead.", extra.join(", ")));
                }
            }
            let req = Request::McpReplace { agent: old.agent, scope: old.scope, old: old.name.clone(), old_def: old_def.value.clone(), name: f.name.clone(), def: f.def.value.clone() };
            out(OUTPUT, &format!("$ {}   (definitions on standard input; not shown)", req.command_line().unwrap_or_default()));
            wb.agent.custom.busy.insert(old.key(), "Save".into());
            super::progress::begin(wb, &old.key(), "Save");
            wb.agent.custom.runs += 1;
            submit(wb, req, Tag::Op { what: label, key: Some(old.key()), after: After::FormSaved });
        }
        (Agent::Claude, Scope::Project) => {
            let was_on = launch_ctx(wb).enabled.get(&old.name) == Some(&old_def.hash());
            let (def, taken) = if how == "reference" { f.def.with_references(&f.name) } else { (f.def.clone(), Vec::new()) };
            if !taken.is_empty() {
                cli(wb, &format!("Save the secret of {} for you only", f.name), Cli::McpAddJson { name: f.name.clone(), scope: Scope::Local }, Some(f.def.value.to_string()), None, After::Nothing);
            }
            if how == "local" {
                cli(wb, &label, Cli::McpAddJson { name: f.name.clone(), scope: Scope::Local }, Some(f.def.value.to_string()), None, After::FormSaved);
                return;
            }
            if f.name != old.name {
                edit_mcp_json(wb, McpJsonEdit::Remove { name: old.name.clone() });
                set_enabled(wb, &old.name, None);
            }
            // you edited it here: what was on stays on, bound to the new definition
            edit_mcp_json(wb, McpJsonEdit::Add { name: f.name.clone(), def: def.value.clone(), enable: was_on });
            out(OUTPUT, &format!("Edited `{}` in .mcp.json{}", old.name, if was_on { " (it stays on for this project, bound to the new definition)" } else { "" }));
            if let Some(x) = wb.agent.custom.form.as_mut() {
                x.saving = false;
            }
        }
        (Agent::Codex, _) => done_err(wb, "Codex has no command for a project's .codex/config.toml: Open Configuration and edit the [mcp_servers] table.".into()),
    }
}

/// Open the edit form of an MCP server.
pub fn edit_mcp(wb: &mut Workbench, cx: &mut Cx, it: &Item) {
    if !require_trust(wb) {
        return;
    }
    match Form::edit(it) {
        // one form at a time: the template form closes first (asking if it changed)
        Some(f) => crate::vault::forms::close_then(wb, cx, move |wb, cx| {
            wb.agent.custom.form = Some(f);
            show_view(wb, cx);
        }),
        None => wb.notify(Level::Warning, &format!("{} has no definition to edit.", it.name)),
    }
}

/// Pin a package-based server to a version (`None`: the latest at each start) and save.
pub fn pin(wb: &mut Workbench, cx: &mut Cx, it: &Item, version: Option<&str>) {
    let Some(def) = it.mcp.as_ref().and_then(|d| control::with_pin(d, version)) else {
        return wb.notify(Level::Info, &format!("{} is not started from a package (npx / uvx) Ferrum can pin.", it.name));
    };
    let Some(mut f) = Form::edit(it) else { return };
    f.def = def;
    out(OUTPUT, &format!("{} `{}`: {}", if version.is_some() { "Pinning" } else { "Using the latest version of" }, it.name, f.args_text()));
    crate::vault::forms::close_then(wb, cx, move |wb, cx| {
        wb.agent.custom.form = Some(f);
        save_form(wb, cx, &json!({}));
    });
}

fn ask(wb: &mut Workbench, args: Value, fields: Vec<(&'static str, String, String)>, then: fn(&mut Workbench, &Value)) {
    // the first field the arguments do not have yet is asked; then the next
    let Some((k, prompt, initial)) = fields.iter().find(|(k, _, _)| args.get(*k).is_none()).cloned() else {
        return then(wb, &args);
    };
    let len = initial.len();
    open_prompt(wb, &prompt, &initial, Some(0..len), move |wb, _cx, t| {
        let mut a = args;
        a[k] = json!(t.trim());
        ask(wb, a, fields, then);
    });
}

fn settings_path(wb: &Workbench, scope: Scope) -> Option<PathBuf> {
    let homes = wb.agent.custom.inv.as_ref().and_then(|i| i.homes.clone()).or_else(|| (!super::super::hostfs::folder_is_remote(wb)).then(Homes::from_env).flatten())?;
    let root = super::super::hostfs::root(wb);
    Some(match scope {
        Scope::User => homes.claude_dir.join("settings.json"),
        Scope::Project => root?.join(".claude/settings.json"),
        Scope::Local => root?.join(".claude/settings.local.json"),
    })
}

/// Edit Hook... (an existing hook) / Add Hook... (`key` absent): event, matcher, command,
/// timeout; written to the hook's settings file through the editor. Never run.
pub fn edit_hook(wb: &mut Workbench, args: &Value) {
    if !require_trust(wb) {
        return;
    }
    let old = args.get("key").and_then(Value::as_str).and_then(|k| item(wb, k));
    let mut a = args.clone();
    if let Some(o) = &old {
        a["scope"] = json!(o.scope.id());
    }
    let Some(scope) = a.get("scope").and_then(Value::as_str).and_then(Scope::parse) else {
        let mut items = vec![QuickItem { label: "User".into(), description: "~/.claude/settings.json · your chats in every folder".into(), id: "user".into(), ..Default::default() }];
        if wb.workspace.is_some() {
            items.push(QuickItem { label: "Project".into(), description: ".claude/settings.json · shared with the repository".into(), id: "project".into(), ..Default::default() });
            items.push(QuickItem { label: "Local".into(), description: ".claude/settings.local.json · this project, just you".into(), id: "local".into(), ..Default::default() });
        }
        open_pick(wb, "Where should the hook go?", items, move |wb, _cx, it| {
            let mut a = a;
            a["scope"] = json!(it.id);
            edit_hook(wb, &a);
        });
        return;
    };
    let (ev0, m0, h0) = old.as_ref().and_then(control::hook_parts).unwrap_or_default();
    if a.get("event").is_none() {
        let items = control::HOOK_EVENTS.iter().map(|(e, w)| QuickItem { label: e.to_string(), description: w.to_string(), id: e.to_string(), ..Default::default() }).collect();
        open_pick(wb, &format!("Hook event{}", if ev0.is_empty() { String::new() } else { format!(" (now {ev0})") }), items, move |wb, _cx, it| {
            let mut a = a;
            a["event"] = json!(it.id);
            edit_hook(wb, &a);
        });
        return;
    }
    let cmd0 = h0.get("command").and_then(Value::as_str).unwrap_or("").to_string();
    let t0 = h0.get("timeout").and_then(Value::as_u64).map(|t| t.to_string()).unwrap_or_default();
    let fields = vec![
        ("matcher", "Matcher (tool name or pattern, e.g. Bash or Edit|Write; empty: every time)".to_string(), m0),
        ("command", "Command the hook runs (Claude Code runs it, never Ferrum)".to_string(), cmd0),
        ("timeout", "Timeout in seconds (empty: Claude Code's default)".to_string(), t0),
    ];
    let _ = scope;
    ask(wb, a, fields, write_hook);
}

fn write_hook(wb: &mut Workbench, a: &Value) {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let (event, matcher, command) = (s("event"), s("matcher"), s("command"));
    if command.is_empty() {
        return wb.notify(Level::Warning, "A hook needs a command.");
    }
    let timeout = match s("timeout").as_str() {
        "" => Value::Null,
        t => match t.parse::<u64>() {
            Ok(n) if n > 0 && n <= 3600 => json!(n),
            _ => return wb.notify(Level::Warning, "The timeout is a number of seconds (1 to 3600)."),
        },
    };
    let Some(scope) = Scope::parse(&s("scope")) else { return };
    let old = a.get("key").and_then(Value::as_str).and_then(|k| item(wb, k));
    let at = old.as_ref().and_then(HookAt::of);
    let Some(path) = old.as_ref().map(|o| o.file.clone()).or_else(|| settings_path(wb, scope)) else { return wb.notify(Level::Warning, "Ferrum does not know where that settings file is: open the Agent Customizations view first.") };
    let hook = json!({"type": "command", "command": command, "timeout": timeout});
    let (e2, m2) = (event.clone(), matcher.clone());
    let transform: TextFn = Arc::new(move |text: &str| control::settings_with_hook(text, at.as_ref(), Some((&e2, &m2, &hook))));
    let what = format!("{} hook {event}{}", if old.is_some() { "Edit" } else { "Add" }, if matcher.is_empty() { String::new() } else { format!(" ({matcher})") });
    out(OUTPUT, &format!("{what}: {} — runs `{command}` (written to the file; never run by Ferrum)", path.display()));
    edit_file(wb, path, &what, false, transform);
    if let Some(o) = old
        && launch_ctx(wb).hooks.contains_key(&control::hook_slot(&o))
    {
        set_hook(wb, &o, false);
        wb.notify(Level::Info, &format!("{} was on: it is off now because its definition changed. Turn it on again to run the new command.", o.name));
    }
}

/// Edit the frontmatter of a skill / command / subagent (description, tools, model,
/// argument hint), then the file opens for the body.
pub fn edit_md(wb: &mut Workbench, it: &Item, args: &Value) {
    if !require_trust(wb) {
        return;
    }
    let Some(hp) = super::super::hostfs::host_path(wb, &it.file) else { return };
    let current = match &hp {
        HostPath::Local(p) => std::fs::read_to_string(p).ok(),
        HostPath::Remote(_) => None,
    }
    .map(|t| ferrum_agent::customize::frontmatter::parse(&t));
    let cur = |k: &str| current.as_ref().and_then(|f| f.get(k)).unwrap_or("").to_string();
    let mut fields = vec![("description", format!("Description of {} (when Claude should use it)", it.name), if cur("description").is_empty() { it.description.clone() } else { cur("description") })];
    match it.section {
        Section::Skills => fields.push(("allowed-tools", "Allowed tools (comma-separated; empty: not limited)".into(), cur("allowed-tools"))),
        Section::Commands => {
            fields.push(("argument-hint", "Argument hint (shown after /name)".into(), cur("argument-hint")));
            fields.push(("allowed-tools", "Allowed tools (comma-separated; empty: not limited)".into(), cur("allowed-tools")));
            fields.push(("model", "Model (empty: the chat's)".into(), cur("model")));
        }
        _ => {
            fields.push(("tools", "Tools (comma-separated; empty: every tool)".into(), cur("tools")));
            fields.push(("model", "Model (sonnet, opus, haiku, inherit; empty: the default)".into(), cur("model")));
        }
    }
    let mut a = args.clone();
    a["key"] = json!(it.key());
    ask(wb, a, fields, write_md);
}

fn write_md(wb: &mut Workbench, a: &Value) {
    let Some(it) = a.get("key").and_then(Value::as_str).and_then(|k| item(wb, k)) else { return };
    let keys: Vec<&'static str> = match it.section {
        Section::Skills => vec!["description", "allowed-tools"],
        Section::Commands => vec!["description", "argument-hint", "allowed-tools", "model"],
        _ => vec!["description", "tools", "model"],
    };
    let set: Vec<(&'static str, Option<String>)> = keys.iter().map(|k| (*k, a.get(*k).and_then(Value::as_str).map(str::to_string).filter(|v| !v.is_empty()))).collect();
    if (it.section != Section::Commands) && set[0].1.is_none() {
        return wb.notify(Level::Warning, "A description is required (Claude Code uses it to decide when to use this).");
    }
    let transform: TextFn = Arc::new(move |text: &str| {
        let pairs: Vec<(&str, Option<&str>)> = set.iter().map(|(k, v)| (*k, v.as_deref())).collect();
        Ok(control::frontmatter_with(text, &pairs))
    });
    out(OUTPUT, &format!("Edit {} `{}`: {} (frontmatter; the body is yours to edit)", it.section.title().trim_end_matches('s').to_lowercase(), it.name, it.file.display()));
    edit_file(wb, it.file.clone(), &format!("Edit {}", it.name), true, transform);
}

// ------------------------------------------------------------------ update

/// Run `cmds` one after another (each on the previous one's success).
pub fn run_chain(wb: &mut Workbench, mut cmds: Vec<(String, Cli)>) {
    if cmds.is_empty() {
        return;
    }
    let (what, c) = cmds.remove(0);
    let key = match &c {
        Cli::PluginUpdate { id } => wb.agent.custom.inv.as_ref().and_then(|i| i.items.iter().find(|x| x.section == Section::Plugins && !x.marketplace && x.name == *id).map(Item::key)),
        _ => None,
    };
    let after = if cmds.is_empty() { After::Nothing } else { After::Then(cmds) };
    cli(wb, &what, c, None, key, after);
}

pub fn update_all(wb: &mut Workbench) {
    if !require_trust(wb) {
        return;
    }
    let Some(inv) = wb.agent.custom.inv.clone() else { return };
    let cmds: Vec<(String, Cli)> = inv
        .items
        .iter()
        .filter(|i| i.section == Section::Plugins && !i.marketplace && control::plugin_update(i).is_some())
        .map(|i| (format!("Update {}", i.name), Cli::PluginUpdate { id: i.name.clone() }))
        .collect();
    if cmds.is_empty() {
        return wb.notify(Level::Info, "No plugin update is known. Check for Updates refreshes the marketplaces first.");
    }
    crate::output::show_named(wb, PLUGINS_OUTPUT);
    run_chain(wb, cmds);
}

pub fn check_updates(wb: &mut Workbench) {
    if !require_trust(wb) {
        return;
    }
    crate::output::show_named(wb, PLUGINS_OUTPUT);
    cli(wb, "Check for plugin updates", Cli::MarketplaceUpdate { name: None }, None, None, After::Nothing);
}

// ------------------------------------------------------------------ menus, commands

/// The view's "More Actions..." menu (VS Code: the view title's `...`).
pub fn title_menu(wb: &Workbench) -> Vec<crate::menu::MenuEntry> {
    use crate::menu::MenuEntry;
    let off = launch_ctx(wb).project_off;
    let mut v = vec![
        // the agents installed but not added to Ferrum (`agent::added`)
        MenuEntry::item("Add Agent...", "workbench.action.chat.addAgent"),
        MenuEntry::Separator,
        MenuEntry::item("Check for Plugin Updates", "agentCustomizations.checkUpdates"),
        MenuEntry::item("Update All Plugins", "agentCustomizations.updateAll"),
        MenuEntry::Separator,
        MenuEntry::item("Add Hook...", "agentCustomizations.addHook"),
        MenuEntry::item("Turn On All User Hooks", "agentCustomizations.userHooksOn"),
    ];
    if !wb.agent.custom.filter.trim().is_empty() {
        let n = super::rows(wb).len();
        v.push(MenuEntry::Separator);
        v.push(MenuEntry::item(&format!("Turn Off All Shown ({n})..."), "agentCustomizations.turnOffShown"));
        v.push(MenuEntry::item(&format!("Turn On All Shown ({n})..."), "agentCustomizations.turnOnShown"));
    }
    if wb.workspace.is_some() {
        v.push(MenuEntry::Separator);
        v.push(if off { MenuEntry::item("Turn On Project Customizations", "agentCustomizations.projectOn") } else { MenuEntry::item("Turn Off All Project Customizations", "agentCustomizations.projectOff") });
        v.push(if launch_ctx(wb).instructions_off { MenuEntry::item("Load This Project's Instructions (CLAUDE.md, rules)", "agentCustomizations.instructionsOn") } else { MenuEntry::item("Do Not Load This Project's Instructions", "agentCustomizations.instructionsOff") });
        v.push(if launch_ctx(wb).project_skills { MenuEntry::item("Do Not Load This Project's Skills, Commands and Subagents", "agentCustomizations.projectSkillsOff") } else { MenuEntry::item("Load This Project's Skills, Commands and Subagents...", "agentCustomizations.projectSkillsOn") });
        v.push(MenuEntry::item("Reset Ferrum's Choices for This Folder", "agentCustomizations.resetFolder"));
    }
    v.push(MenuEntry::Separator);
    v.push(MenuEntry::item("Show Output", "agentCustomizations.showOutput"));
    v
}

pub fn install(wb: &mut Workbench) {
    use crate::commands::Command;
    let c = &mut wb.commands;
    let cat = "Agent Customizations";
    c.register(Command::new("agentCustomizations.toggle", "Toggle", |wb, _cx, a| with_item(wb, a, |wb, it| toggle(wb, &it))).category(cat));
    c.register(Command::new("agentCustomizations.enableHere", "Enable for This Project", |wb, _cx, a| with_item(wb, a, |wb, it| switch(wb, &it, true, true))).category(cat));
    c.register(Command::new("agentCustomizations.disableHere", "Disable for This Project", |wb, _cx, a| with_item(wb, a, |wb, it| switch(wb, &it, false, true))).category(cat));
    c.register(
        Command::new("agentCustomizations.edit", "Edit...", |wb, cx, a| {
            with_item(wb, a, |wb, it| match it.section {
                Section::Mcp => edit_mcp(wb, cx, &it),
                Section::Hooks => edit_hook(wb, a),
                Section::Skills | Section::Commands | Section::Subagents => edit_md(wb, &it, a),
                _ => open_item(wb, cx, &it),
            })
        })
        .category(cat),
    );
    c.register(Command::new("agentCustomizations.addHook", "Add Hook...", |wb, _cx, a| edit_hook(wb, &json!({"scope": a.get("scope").cloned().unwrap_or(Value::Null), "event": a.get("event").cloned().unwrap_or(Value::Null), "matcher": a.get("matcher").cloned().unwrap_or(Value::Null), "command": a.get("command").cloned().unwrap_or(Value::Null), "timeout": a.get("timeout").cloned().unwrap_or(Value::Null)}).as_object().map(|o| Value::Object(o.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect())).unwrap_or_default())).category(cat));
    c.register(Command::new("agentCustomizations.userHooksOn", "Turn On All User Hooks", |wb, _cx, _| all_user_hooks_on(wb)).category(cat));
    c.register(Command::new("agentCustomizations.restart", "Restart Server", |wb, _cx, a| {
        with_item(wb, a, |wb, it| {
            out(OUTPUT, &format!("Restart `{}` in the running chats (mcp_reconnect)", it.name));
            if apply_live(wb, Live::Reconnect(it.name.clone())) == 0 {
                wb.notify(Level::Info, "No running Claude Code chat uses it; it starts with the next chat.");
            }
        })
    }).category(cat));
    c.register(Command::new("agentCustomizations.useLatest", "Use Latest Version", |wb, cx, a| with_item(wb, a, |wb, it| pin(wb, cx, &it, None))).category(cat));
    c.register(
        Command::new("agentCustomizations.pinVersion", "Pin Version...", |wb, cx, a| {
            let v = a.get("version").and_then(Value::as_str).map(str::to_string);
            with_item(wb, a, |wb, it| match v {
                Some(v) => pin(wb, cx, &it, Some(&v)),
                None => {
                    let cur = it.mcp.as_ref().and_then(control::package_pin).and_then(|p| p.version).unwrap_or_default();
                    let len = cur.len();
                    open_prompt(wb, &format!("Version of {} to pin (Ferrum does not look it up; the package manager fetches it at the next start)", it.name), &cur, Some(0..len), move |wb, cx, t| {
                        if !t.trim().is_empty() {
                            pin(wb, cx, &it, Some(t.trim()));
                        }
                    });
                }
            })
        })
        .category(cat),
    );
    c.register(Command::new("agentCustomizations.updateAll", "Update All Plugins", |wb, _cx, _| update_all(wb)).category(cat));
    c.register(Command::new("agentCustomizations.checkUpdates", "Check for Plugin Updates", |wb, _cx, _| check_updates(wb)).category(cat));
    c.register(Command::new("agentCustomizations.projectOff", "Turn Off All Project Customizations", |wb, _cx, _| set_project_off(wb, true)).category(cat));
    c.register(Command::new("agentCustomizations.projectOn", "Turn On Project Customizations", |wb, _cx, _| set_project_off(wb, false)).category(cat));
    c.register(
        Command::new("agentCustomizations.projectSkillsOn", "Load This Project's Skills, Commands and Subagents...", |wb, _cx, _| super::set_project_skills(wb, true, false)).category(cat),
    );
    c.register(Command::new("agentCustomizations.projectSkillsOff", "Do Not Load This Project's Skills, Commands and Subagents", |wb, _cx, _| super::set_project_skills(wb, false, false)).category(cat));
    c.register(Command::new("agentCustomizations.instructionsOn", "Load This Project's Instructions (CLAUDE.md, rules)", |wb, _cx, _| super::set_instructions(wb, true)).category(cat));
    c.register(Command::new("agentCustomizations.instructionsOff", "Do Not Load This Project's Instructions", |wb, _cx, _| super::set_instructions(wb, false)).category(cat));
    c.register(Command::new("agentCustomizations.resetFolder", "Reset Ferrum's Choices for This Folder", |wb, _cx, a| reset_folder(wb, a.get("confirmed").and_then(Value::as_bool) == Some(true))).category(cat));
    c.register(
        Command::new("agentCustomizations.moreActions", "More Actions...", |wb, _cx, a| {
            let x = a.get("x").and_then(Value::as_f64).unwrap_or(200.0) as f32;
            let y = a.get("y").and_then(Value::as_f64).unwrap_or(80.0) as f32;
            let m = title_menu(wb);
            wb.open_context_menu(ferrum_gfx::Point::new(x, y), m);
        })
        .category(cat),
    );
}

//! Ferrum's own switches for what Claude Code loads ("Turning
//! things on and off"): every item gets ON / OFF, applied through the `--settings` document
//! of Ferrum's launch (Claude Code's FLAG settings layer, which the user's files cannot
//! override and which Ferrum never writes to disk outside its private launch files).
//!
//! What was read from Claude Code 2.1.332 (its help and its code, no session started):
//! * `skillOverrides` (settings schema: "Per-skill listing overrides keyed by skill name",
//!   values `on` / `name-only` / `user-invocable-only` / `off`); the flag layer is read
//!   before the user's files (`["policySettings","flagSettings"]` first): a skill or command
//!   Ferrum turns off is `"off"` in the launch's `--settings`.
//! * subagents: a deny rule `Agent(<name>)` removes that agent ("a deny rule, the
//!   Agent(x,y) allowlist ... excludes it"): `permissions.deny` of the launch's settings.
//! * `enabledPlugins` is a merged settings key: a plugin turned on / off for one folder is
//!   `enabledPlugins.<id>` of the launch's settings.
//! * hooks: with `disableAllHooks` set by the user or flag layer only managed hooks run;
//!   without it the hooks of every loaded source (user settings, `--settings`, plugins) are
//!   merged. So Ferrum lifts `disableAllHooks` only when EVERY user hook is turned on (a flag
//!   cannot take one user hook out), and then passes exactly the turned-on project / local
//!   hooks in `--settings`.

use super::{Agent, Homes, Inventory, Item, LaunchCtx, McpDef, Scope, Section, State, disabled_by_user, state_of};
use serde_json::{Map, Value, json};
use std::path::Path;

/// The hook events offered by the Edit Hook form (Claude Code's hook events).
pub const HOOK_EVENTS: &[(&str, &str)] = &[
    ("PreToolUse", "before a tool runs (matcher: tool name, e.g. Bash or Edit|Write)"),
    ("PostToolUse", "after a tool succeeded (matcher: tool name)"),
    ("PermissionRequest", "when a permission prompt is shown (matcher: tool name)"),
    ("UserPromptSubmit", "when you send a message"),
    ("Notification", "when Claude Code sends a notification"),
    ("Stop", "when the agent finishes its answer"),
    ("SubagentStop", "when a subagent finishes"),
    ("PreCompact", "before the conversation is compacted (matcher: manual / auto)"),
    ("SessionStart", "when a session starts or resumes (matcher: startup / resume / clear / compact)"),
    ("SessionEnd", "when a session ends"),
];

fn sha16(s: &str) -> String {
    crate::sha256::hex(&crate::sha256::sha256(s.as_bytes()))[..16].to_string()
}

/// The identity of one hook definition (event, matcher, the hook object).
pub fn hook_hash(event: &str, matcher: &str, hook: &Value) -> String {
    sha16(&json!({"event": event, "matcher": matcher, "hook": hook}).to_string())
}

/// The switch slot of a hook: its scope and its name (event, matcher, position).
pub fn hook_slot(it: &Item) -> String {
    format!("{}:{}", it.scope.id(), it.name)
}

pub fn hook_hash_of(it: &Item) -> String {
    it.extra.get("hash").and_then(Value::as_str).unwrap_or("").to_string()
}

/// (event, matcher, hook object) of a hook item.
pub fn hook_parts(it: &Item) -> Option<(String, String, Value)> {
    let e = it.extra.get("event")?.as_str()?.to_string();
    let m = it.extra.get("matcher").and_then(Value::as_str).unwrap_or("").to_string();
    Some((e, m, it.extra.get("hook")?.clone()))
}

/// Is this hook turned on (bound to exactly its definition)?
pub fn hook_on(it: &Item, ctx: &LaunchCtx) -> bool {
    ctx.hooks.get(&hook_slot(it)).is_some_and(|h| *h == hook_hash_of(it))
}

/// What the launch does with hooks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookPlan {
    /// `disableAllHooks` is left out: the user's hooks, the enabled plugins' hooks and
    /// `project` run.
    pub lift: bool,
    /// The project / local hooks passed in `--settings` (Active ones).
    pub project: Vec<String>,
    /// User hooks: how many exist, how many are turned on.
    pub user_total: usize,
    pub user_on: usize,
    /// Enabled plugins that bring hooks (they run too once hooks are lifted).
    pub plugin_hooks: Vec<String>,
}

fn claude_hooks(inv: &Inventory) -> impl Iterator<Item = &Item> {
    inv.items.iter().filter(|i| i.agent == Agent::Claude && i.section == Section::Hooks)
}

pub fn hook_plan(inv: &Inventory, ctx: &LaunchCtx) -> HookPlan {
    let user: Vec<&Item> = claude_hooks(inv).filter(|i| i.scope == Scope::User && i.diags.is_empty()).collect();
    let user_on = user.iter().filter(|i| hook_on(i, ctx)).count();
    let project: Vec<String> = if ctx.trusted && !ctx.project_off {
        claude_hooks(inv).filter(|i| i.scope != Scope::User && hook_on(i, ctx)).map(|i| i.key()).collect()
    } else {
        Vec::new()
    };
    let any = user_on > 0 || !project.is_empty();
    let lift = any && user_on == user.len();
    let plugin_hooks = inv
        .items
        .iter()
        .filter(|i| i.section == Section::Plugins && !i.marketplace && i.extra.pointer("/contributes/hooks").and_then(Value::as_array).is_some_and(|a| !a.is_empty()))
        .filter(|i| state_of(inv, i, ctx) == State::Active)
        .map(|i| i.name.clone())
        .collect();
    HookPlan { lift, project: if lift { project } else { Vec::new() }, user_total: user.len(), user_on, plugin_hooks }
}

/// The state of a hook (see the module rules).
pub fn hook_state(inv: &Inventory, it: &Item, ctx: &LaunchCtx) -> State {
    if ctx.claude_project_settings {
        return State::Active;
    }
    let on = hook_on(it, ctx);
    if !on {
        return match ctx.hooks.get(&hook_slot(it)) {
            Some(_) => State::Off(super::OFF_CHANGED.into()),
            None => State::Off(super::OFF_HOOKS.into()),
        };
    }
    let plan = hook_plan(inv, ctx);
    if plan.lift {
        return State::Active;
    }
    let off = plan.user_total - plan.user_on;
    State::Off(format!(
        "Turned on, but not run: Claude Code reads the hooks of ~/.claude/settings.json all together, and {off} of your {} user hook{} {} off. Ferrum keeps every hook off until all your user hooks are on (Turn On All User Hooks) or the ones you do not want are removed.",
        plan.user_total,
        if plan.user_total == 1 { "" } else { "s" },
        if off == 1 { "is" } else { "are" }
    ))
}

/// The `--settings` document of a Claude Code launch: Ferrum's switches in Claude Code's
/// flag settings layer. `{"disableAllHooks": true}` alone when nothing else is switched.
pub fn claude_launch_settings(inv: &Inventory, ctx: &LaunchCtx) -> Value {
    let mut doc = Map::new();
    let plan = hook_plan(inv, ctx);
    if !ctx.claude_project_settings {
        // the project's setting source is loaded for its skills: every hook stays off at the
        // flag level (a lifted `disableAllHooks` would merge the project's own hooks too)
        if ctx.loads_project_skills() {
            doc.insert("disableAllHooks".into(), json!(true));
            // the project's command helpers: set back in the flag layer (above the
            // project's) to the user's own value, or empty ("not set")
            for k in inv.project_helper_keys.iter().filter(|k| super::FLAG_NEUTRALISED.contains(&k.as_str())) {
                doc.insert(k.clone(), inv.user_helpers.get(k).cloned().unwrap_or_else(|| json!("")));
            }
        } else if plan.lift {
            let mut hooks: Map<String, Value> = Map::new();
            for it in claude_hooks(inv).filter(|i| plan.project.contains(&i.key())) {
                let Some((event, matcher, hook)) = hook_parts(it) else { continue };
                let groups = hooks.entry(event).or_insert_with(|| json!([])).as_array_mut().map(std::mem::take).unwrap_or_default();
                let mut groups = groups;
                match groups.iter_mut().find(|g| g.get("matcher").and_then(Value::as_str).unwrap_or("") == matcher) {
                    Some(g) => {
                        if let Some(a) = g.get_mut("hooks").and_then(Value::as_array_mut) {
                            a.push(hook);
                        }
                    }
                    None => groups.push(if matcher.is_empty() { json!({"hooks": [hook]}) } else { json!({"matcher": matcher, "hooks": [hook]}) }),
                }
                let ev = it.extra.get("event").and_then(Value::as_str).unwrap_or("").to_string();
                hooks.insert(ev, Value::Array(groups));
            }
            if !hooks.is_empty() {
                doc.insert("hooks".into(), Value::Object(hooks));
            }
        } else {
            doc.insert("disableAllHooks".into(), json!(true));
        }
    }
    if ctx.trusted {
        let mut overrides = Map::new();
        let mut deny = Vec::new();
        for it in inv.items.iter().filter(|i| i.agent == Agent::Claude && matches!(i.section, Section::Skills | Section::Commands | Section::Subagents)) {
            if disabled_by_user(it, ctx).is_none() {
                continue;
            }
            if it.section == Section::Subagents {
                deny.push(json!(format!("Agent({})", it.name)));
            } else {
                overrides.insert(it.name.clone(), json!("off"));
            }
        }
        if !overrides.is_empty() {
            doc.insert("skillOverrides".into(), Value::Object(overrides));
        }
        if !deny.is_empty() {
            doc.insert("permissions".into(), json!({"deny": deny}));
        }
        let mut plugins: Map<String, Value> = ctx
            .plugins
            .iter()
            .filter(|(id, on)| !(**on && ctx.project_off) && inv.items.iter().any(|i| i.section == Section::Plugins && !i.marketplace && &i.name == *id))
            .map(|(id, on)| (id.clone(), json!(on)))
            .collect();
        // a plugin only the PROJECT enables stays off while its setting source is loaded
        // (its skills, hooks and MCP servers): the user turns it on in this view
        if ctx.loads_project_skills() && !ctx.claude_project_settings {
            // (every key the project lists, whatever its value; the user's own choice by
            // Claude Code's comparison of ids: NFC, lower-case)
            let mine: std::collections::BTreeSet<String> = inv.user_plugins.iter().map(|p| super::plugin_key(p)).collect();
            for p in inv.project_plugins.iter().filter(|p| !mine.contains(&super::plugin_key(p))) {
                plugins.entry(p.clone()).or_insert(json!(false));
            }
        }
        if !plugins.is_empty() {
            doc.insert("enabledPlugins".into(), Value::Object(plugins));
        }
    }
    Value::Object(doc)
}

/// The live `skillOverrides` of running sessions (`apply_flag_settings`): every Claude
/// skill / command: "off" when turned off in Ferrum, else what Claude Code's own setting
/// says (its `skillOverrides`, "on" when none), so a flag value never undoes the user's own.
pub fn live_skill_overrides(inv: &Inventory, ctx: &LaunchCtx) -> Value {
    let mut m = Map::new();
    for it in inv.items.iter().filter(|i| i.agent == Agent::Claude && matches!(i.section, Section::Skills | Section::Commands)) {
        let v = if disabled_by_user(it, ctx).is_some() { "off".to_string() } else { inv.skill_overrides.get(&it.name).cloned().unwrap_or_else(|| "on".into()) };
        m.insert(it.name.clone(), json!(v));
    }
    Value::Object(m)
}

/// The digest the project-configuration gate's key gets for every Ferrum switch of this
/// folder (`None`: nothing switched; the launch is the plain safe launch).
pub fn switches_digest(inv: &Inventory, ctx: &LaunchCtx) -> Option<String> {
    let doc = claude_launch_settings(inv, ctx);
    let plain = doc == json!({"disableAllHooks": true}) || doc == json!({});
    let mcp = super::mcp::enabled_digest(inv, ctx);
    if plain && mcp.is_none() && !ctx.project_off {
        return None;
    }
    Some(sha16(&format!("{doc}|{}|{}", mcp.unwrap_or_default(), ctx.project_off)))
}

// ------------------------------------------------------------------------------ plugins

fn read_json(p: &Path) -> Option<Value> {
    let md = std::fs::metadata(p).ok()?;
    if !md.is_file() || md.len() > super::MAX_FILE {
        return None;
    }
    serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()
}

fn names_in(dir: &Path, skill_dirs: bool) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<String> = rd
        .flatten()
        .take(300)
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            let p = e.path();
            if skill_dirs {
                p.join("SKILL.md").is_file().then_some(n)
            } else {
                n.strip_suffix(".md").filter(|_| p.is_file()).map(str::to_string)
            }
        })
        .collect();
    v.sort();
    v
}

/// What an installed plugin is and brings (its manifest and folders; nothing executed) and
/// the newest version its marketplace copy on disk names (no network).
pub fn plugin_facts(h: &Homes, id: &str, ins: &Value, install: &Path) -> Value {
    let manifest = read_json(&install.join(".claude-plugin/plugin.json")).unwrap_or(Value::Null);
    let installed = ins.get("version").and_then(Value::as_str).unwrap_or("").to_string();
    let sha = ins.get("gitCommitSha").and_then(Value::as_str).unwrap_or("").to_string();
    let mut hooks: Vec<String> = manifest.get("hooks").and_then(Value::as_object).map(|o| o.keys().cloned().collect()).unwrap_or_default();
    if let Some(o) = read_json(&install.join("hooks/hooks.json")).and_then(|v| v.get("hooks").cloned()).as_ref().and_then(Value::as_object) {
        hooks.extend(o.keys().cloned());
    }
    hooks.sort();
    hooks.dedup();
    let mut mcp: Vec<String> = manifest.get("mcpServers").and_then(Value::as_object).map(|o| o.keys().cloned().collect()).unwrap_or_default();
    if let Some(o) = read_json(&install.join(".mcp.json")).and_then(|v| v.get("mcpServers").cloned()).as_ref().and_then(Value::as_object) {
        mcp.extend(o.keys().cloned());
    }
    mcp.sort();
    mcp.dedup();
    let contributes = json!({
        "commands": names_in(&install.join("commands"), false),
        "skills": names_in(&install.join("skills"), true),
        "agents": names_in(&install.join("agents"), false),
        "hooks": hooks,
        "mcpServers": mcp,
    });
    // the marketplace's copy (as of its last update): `version`, a pinned `sha`, or the
    // plugin's own manifest inside the marketplace folder
    let mut latest: Option<String> = None;
    if let Some((name, mk)) = id.split_once('@') {
        let known = read_json(&h.claude_dir.join("plugins/known_marketplaces.json")).unwrap_or(Value::Null);
        let loc = known.get(mk).and_then(|m| m.get("installLocation")).and_then(Value::as_str).map(std::path::PathBuf::from).unwrap_or_else(|| h.claude_dir.join("plugins/marketplaces").join(mk));
        if let Some(entry) = read_json(&loc.join(".claude-plugin/marketplace.json")).and_then(|m| m.get("plugins").and_then(Value::as_array).and_then(|a| a.iter().find(|p| p.get("name").and_then(Value::as_str) == Some(name)).cloned())) {
            if let Some(v) = entry.get("version").and_then(Value::as_str).filter(|v| !v.is_empty() && *v != installed) {
                latest = Some(v.to_string());
            } else if let Some(s) = entry.pointer("/source/sha").and_then(Value::as_str).filter(|s| !sha.is_empty() && *s != sha) {
                latest = Some(s.chars().take(12).collect());
            } else if let Some(rel) = entry.get("source").and_then(Value::as_str).filter(|s| s.starts_with("./")) {
                let local = loc.join(rel.trim_start_matches("./"));
                if let Some(v) = read_json(&local.join(".claude-plugin/plugin.json")).and_then(|m| m.get("version").and_then(Value::as_str).map(str::to_string)).filter(|v| !installed.is_empty() && *v != installed && !installed.starts_with(v.as_str())) {
                    latest = Some(v);
                }
            }
        }
    }
    json!({"manifest": manifest, "version": installed, "latest": latest, "contributes": contributes})
}

/// The newer version the marketplace names (`None`: none known).
pub fn plugin_update(it: &Item) -> Option<String> {
    it.extra.get("latest").and_then(Value::as_str).map(str::to_string)
}

// ------------------------------------------------------------------------- MCP packages

/// A package-based stdio server (`npx` / `uvx` / `bunx` / `pnpm dlx`): the package word in
/// its arguments and the version it is pinned to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub manager: String,
    /// Index of the package word in `args`.
    pub index: usize,
    pub package: String,
    /// `None`: not pinned (the manager takes the latest at each start).
    pub version: Option<String>,
}

pub fn package_pin(def: &McpDef) -> Option<Pin> {
    let cmd = def.command()?;
    let prog = Path::new(cmd).file_name()?.to_string_lossy().into_owned();
    let prog = prog.trim_end_matches(".cmd").trim_end_matches(".exe").to_string();
    let args = def.args();
    let python = matches!(prog.as_str(), "uvx" | "pipx");
    if !matches!(prog.as_str(), "npx" | "uvx" | "bunx" | "pipx" | "pnpx") {
        return None;
    }
    // the first word that is not an option (`--from x` names the package for uvx)
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--from" && python {
            return split_pkg(&args[i + 1..].first()?.clone(), true).map(|(p, v)| Pin { manager: prog.clone(), index: i + 1, package: p, version: v });
        }
        if a.starts_with('-') {
            i += if matches!(a.as_str(), "-p" | "--package" | "--python" | "--with") { 2 } else { 1 };
            continue;
        }
        return split_pkg(a, python).map(|(p, v)| Pin { manager: prog.clone(), index: i, package: p, version: v });
    }
    None
}

fn split_pkg(w: &str, python: bool) -> Option<(String, Option<String>)> {
    if w.contains('/') && !w.starts_with('@') || w.contains(':') {
        return None; // a path or a URL, not a package
    }
    if python {
        if let Some((p, v)) = w.split_once("==") {
            return Some((p.to_string(), Some(v.to_string())));
        }
        if let Some((p, v)) = w.split_once('@') {
            return Some((p.to_string(), Some(v.to_string()).filter(|v| v != "latest")));
        }
        return Some((w.to_string(), None));
    }
    // npm: `@scope/name@1.2.3`, `name@1.2.3`, `name@latest`
    let at = if let Some(rest) = w.strip_prefix('@') { rest.find('@').map(|i| i + 1) } else { w.find('@') };
    match at {
        Some(i) => Some((w[..i].to_string(), Some(w[i + 1..].to_string()).filter(|v| !v.is_empty() && v != "latest"))),
        None => Some((w.to_string(), None)),
    }
}

/// The definition with its package pinned to `version` (`None`: the latest at each start).
/// Everything else in the definition is kept.
pub fn with_pin(def: &McpDef, version: Option<&str>) -> Option<McpDef> {
    let pin = package_pin(def)?;
    let python = matches!(pin.manager.as_str(), "uvx" | "pipx");
    let word = match (version, python) {
        (Some(v), true) => format!("{}=={v}", pin.package),
        (Some(v), false) => format!("{}@{v}", pin.package),
        (None, true) => pin.package.clone(),
        (None, false) => format!("{}@latest", pin.package),
    };
    let mut d = def.clone();
    let a = d.value.get_mut("args")?.as_array_mut()?;
    *a.get_mut(pin.index)? = json!(word);
    Some(d)
}

// ---------------------------------------------------------------------- settings files

/// `text` (a JSON object) with the top-level member `key` set to `value` (`None`: removed);
/// every other byte is kept. The member is written pretty-printed.
pub fn json_set_member(text: &str, key: &str, value: Option<&Value>) -> Result<String, String> {
    let v: Value = if text.trim().is_empty() { json!({}) } else { serde_json::from_str(text).map_err(|e| format!("the file is not valid JSON ({e}); fix it first"))? };
    if !v.is_object() {
        return Err("the file is not a JSON object".into());
    }
    if text.trim().is_empty() {
        let mut o = Map::new();
        if let Some(x) = value {
            o.insert(key.into(), x.clone());
        }
        return Ok(format!("{}\n", serde_json::to_string_pretty(&Value::Object(o)).unwrap_or_default()));
    }
    let pretty = |x: &Value| serde_json::to_string_pretty(x).unwrap_or_default().lines().enumerate().map(|(n, l)| if n == 0 { l.to_string() } else { format!("  {l}") }).collect::<Vec<_>>().join("\n");
    let obj = text.find('{').ok_or("no object")?;
    match (super::mcp::member_span(text, obj, key), value) {
        (Some((ks, vend)), Some(x)) => {
            let colon = text[ks..vend].find(':').map(|c| ks + c + 1).ok_or("bad member")?;
            Ok(format!("{} {}{}", &text[..colon], pretty(x), &text[vend..]))
        }
        (Some((ks, vend)), None) => {
            // the member and one comma next to it
            let after = &text[vend..];
            let trimmed = after.trim_start();
            if let Some(rest) = trimmed.strip_prefix(',') {
                let line_start = text[..ks].rfind('\n').map(|p| p + 1).unwrap_or(ks);
                let start = if text[line_start..ks].trim().is_empty() { line_start } else { ks };
                let rest_trim = rest.trim_start_matches([' ', '\t']);
                let rest_trim = rest_trim.strip_prefix('\n').unwrap_or(rest_trim);
                Ok(format!("{}{}", &text[..start], rest_trim))
            } else {
                // the last member: remove the comma before it
                let before = text[..ks].trim_end();
                let before = before.strip_suffix(',').unwrap_or(before);
                Ok(format!("{before}{after}"))
            }
        }
        (None, Some(x)) => {
            let rest = &text[obj + 1..];
            let empty = rest.trim_start().starts_with('}');
            Ok(format!("{}\n  {}: {}{}{}", &text[..=obj], serde_json::to_string(key).unwrap_or_default(), pretty(x), if empty { "\n" } else { "," }, if empty { rest.trim_start() } else { rest }))
        }
        (None, None) => Ok(text.to_string()),
    }
}

/// Where a hook sits in its settings file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookAt {
    pub event: String,
    pub group: usize,
    pub index: usize,
}

impl HookAt {
    pub fn of(it: &Item) -> Option<HookAt> {
        Some(HookAt { event: it.extra.get("event")?.as_str()?.to_string(), group: it.extra.get("group")?.as_u64()? as usize, index: it.extra.get("index")?.as_u64()? as usize })
    }
}

/// The settings text with a hook replaced (`old` + `new`), added (`new`) or removed
/// (`old`). Only the `hooks` member is rewritten; anything else in the hook object the form
/// does not show is kept (`new` is merged over the old hook object).
pub fn settings_with_hook(text: &str, old: Option<&HookAt>, new: Option<(&str, &str, &Value)>) -> Result<String, String> {
    let v: Value = if text.trim().is_empty() { json!({}) } else { serde_json::from_str(text).map_err(|e| format!("the settings file is not valid JSON ({e}); fix it first"))? };
    let mut hooks = v.get("hooks").cloned().unwrap_or_else(|| json!({}));
    if !hooks.is_object() {
        return Err("\"hooks\" is not an object".into());
    }
    let mut kept_fields = Map::new();
    if let Some(at) = old {
        let groups = hooks.get_mut(&at.event).and_then(Value::as_array_mut).ok_or("the hook is no longer in the file (reload the view)")?;
        let g = groups.get_mut(at.group).ok_or("the hook is no longer in the file (reload the view)")?;
        let list = g.get_mut("hooks").and_then(Value::as_array_mut).ok_or("the hook is no longer in the file")?;
        if at.index >= list.len() {
            return Err("the hook is no longer in the file (reload the view)".into());
        }
        if let Value::Object(o) = list.remove(at.index) {
            kept_fields = o;
        }
        if list.is_empty() {
            groups.remove(at.group);
        }
        if groups.is_empty()
            && let Some(o) = hooks.as_object_mut()
        {
            o.remove(&at.event);
        }
    }
    if let Some((event, matcher, hook)) = new {
        let mut h = kept_fields;
        if let Some(o) = hook.as_object() {
            for (k, x) in o {
                if x.is_null() {
                    h.remove(k);
                } else {
                    h.insert(k.clone(), x.clone());
                }
            }
        }
        let o = hooks.as_object_mut().ok_or("bad hooks")?;
        let groups = o.entry(event.to_string()).or_insert_with(|| json!([]));
        let arr = groups.as_array_mut().ok_or("bad hooks")?;
        match arr.iter_mut().find(|g| g.get("matcher").and_then(Value::as_str).unwrap_or("") == matcher) {
            Some(g) => {
                if let Some(a) = g.get_mut("hooks").and_then(Value::as_array_mut) {
                    a.push(Value::Object(h));
                }
            }
            None => arr.push(if matcher.is_empty() { json!({"hooks": [h]}) } else { json!({"matcher": matcher, "hooks": [h]}) }),
        }
    }
    let empty = hooks.as_object().is_some_and(Map::is_empty);
    json_set_member(text, "hooks", if empty { None } else { Some(&hooks) })
}

/// Markdown text with the frontmatter keys set (`None`: removed); the body and the other
/// keys are kept. A file without frontmatter gets one.
pub fn frontmatter_with(text: &str, set: &[(&str, Option<&str>)]) -> String {
    let (mut lines, body): (Vec<String>, &str) = match text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n")) {
        Some(rest) => match rest.find("\n---") {
            Some(end) => {
                let fm = &rest[..end];
                let after = &rest[end + 4..];
                let after = after.strip_prefix('\n').or_else(|| after.strip_prefix("\r\n")).unwrap_or(after);
                (fm.lines().map(str::to_string).collect(), after)
            }
            None => (Vec::new(), text),
        },
        None => (Vec::new(), text),
    };
    for (k, v) in set {
        let pos = lines.iter().position(|l| l.split_once(':').is_some_and(|(a, _)| a.trim() == *k));
        let quote = |s: &str| if s.contains(": ") || s.starts_with(['"', '\'', '[', '{', '>', '|', '#', '&', '*', '!', '%', '@', '`']) { format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")) } else { s.to_string() };
        match (pos, v) {
            (Some(i), Some(v)) => lines[i] = format!("{k}: {}", quote(v)),
            (Some(i), None) => {
                lines.remove(i);
            }
            (None, Some(v)) => lines.push(format!("{k}: {}", quote(v))),
            (None, None) => {}
        }
    }
    format!("---\n{}\n---\n{}", lines.join("\n"), body)
}

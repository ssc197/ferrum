use super::*;
use serde_json::json;

/// A home with user / local scope configuration and a project with every kind of item.
pub fn fixture(d: &Path) -> (PathBuf, Homes) {
    let root = d.join("repo");
    let homes = Homes { home: d.join("home"), claude_dir: d.join("home/.claude"), claude_json: d.join("home/.claude.json"), codex_home: d.join("home/.codex") };
    let w = |p: PathBuf, t: &str| {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, t).unwrap();
    };
    w(
        homes.claude_json.clone(),
        &serde_json::to_string_pretty(&json!({
            "numStartups": 3,
            "mcpServers": {"memory": {"type": "stdio", "command": "npx", "args": ["-y", "@modelcontextprotocol/server-memory"], "env": {}}},
            "projects": {root.to_string_lossy(): {"mcpServers": {"pg": {"type": "stdio", "command": "/usr/bin/pg-mcp", "args": [], "env": {"PG_PASSWORD": "hunter2"}}}}}
        }))
        .unwrap(),
    );
    w(root.join(".mcp.json"), "{\n  \"mcpServers\": {\n    \"github\": {\"command\": \"npx\", \"args\": [\"-y\", \"@modelcontextprotocol/server-github\"]},\n    \"docs\": {\"type\": \"http\", \"url\": \"https://docs.example.com/mcp\"}\n  }\n}\n");
    w(homes.claude_dir.join("skills/pdf/SKILL.md"), "---\nname: pdf\ndescription: Fill PDF forms\n---\nBody\n");
    w(root.join(".claude/skills/release/SKILL.md"), "---\nname: release\n---\nno description\n");
    w(root.join(".claude/commands/review.md"), "---\ndescription: Review the diff\n---\nReview $ARGUMENTS\n");
    w(root.join(".claude/commands/git/sync.md"), "Sync with upstream\n");
    w(root.join(".claude/agents/tester.md"), "---\nname: tester\ndescription: Writes tests\nmodel: haiku\n---\nYou write tests.\n");
    w(root.join(".claude/settings.json"), "{\"hooks\": {\"PreToolUse\": [{\"matcher\": \"Bash\", \"hooks\": [{\"type\": \"command\", \"command\": \"./check.sh\"}]}]}}");
    w(homes.claude_dir.join("settings.json"), "{\"enabledPlugins\": {\"caveman@caveman\": true}, \"hooks\": {\"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"notify-send done\"}]}]}}");
    w(homes.claude_dir.join("plugins/installed_plugins.json"), "{\"version\": 2, \"plugins\": {\"caveman@caveman\": [{\"scope\": \"user\", \"installPath\": \"/x\", \"version\": \"1.0\"}], \"other@m\": [{\"scope\": \"project\", \"projectPath\": \"/elsewhere\"}], \"off@m\": [{\"scope\": \"user\", \"version\": \"2\"}]}}");
    w(homes.claude_dir.join("plugins/known_marketplaces.json"), "{\"m\": {\"source\": {\"source\": \"github\", \"repo\": \"o/m\"}}}");
    w(root.join("CLAUDE.md"), "# Repo rules\nSee @docs/style.md and @missing.md\n");
    w(root.join("docs/style.md"), "style");
    w(root.join("AGENTS.md"), "# Agents\n");
    w(homes.codex_home.join("config.toml"), &format!("[projects.\"{}\"]\ntrust_level = \"untrusted\"\n\n[mcp_servers.search]\ncommand = \"search-mcp\"\n", root.display()));
    w(root.join(".codex/config.toml"), "[mcp_servers.local-db]\ncommand = \"db-mcp\"\n");
    (root, homes)
}

fn by<'a>(inv: &'a Inventory, section: Section, scope: Scope, name: &str) -> &'a Item {
    inv.items.iter().find(|i| i.section == section && i.scope == scope && i.name == name).unwrap_or_else(|| panic!("{section:?} {scope:?} {name}: {:#?}", inv.items.iter().map(|i| i.key()).collect::<Vec<_>>()))
}

#[test]
fn every_scope_and_state() {
    let d = tempfile::tempdir().unwrap();
    let (root, homes) = fixture(d.path());
    let inv = scan(Some(&root), Some(&homes));
    assert!(inv.problems.is_empty(), "{:?}", inv.problems);
    let ctx = LaunchCtx { trusted: true, ..Default::default() };
    let st = |i: &Item| state_of(&inv, i, &ctx);

    let memory = by(&inv, Section::Mcp, Scope::User, "memory");
    assert_eq!(st(memory), State::Active, "the user's own servers load out of the box");
    assert!(memory.cli_owned && memory.line > 0);
    assert_eq!(st(by(&inv, Section::Mcp, Scope::Local, "pg")), State::Active);
    let gh = by(&inv, Section::Mcp, Scope::Project, "github");
    assert_eq!(st(gh), State::Off(OFF_PROJECT_MCP.into()));
    assert_eq!(gh.line, 3);
    assert_eq!(by(&inv, Section::Skills, Scope::User, "pdf").description, "Fill PDF forms");
    assert!(matches!(st(by(&inv, Section::Skills, Scope::Project, "release")), State::Error(e) if e.contains("description")));
    assert_eq!(st(by(&inv, Section::Commands, Scope::Project, "review")), State::Off(OFF_PROJECT_DIRS.into()), "verified: not loaded with --setting-sources user");
    // "Load this project's instructions" is on by default in a trusted folder: Ferrum
    // passes them (Claude Code would not read them under --setting-sources user)
    assert_eq!(st(by(&inv, Section::Instructions, Scope::Project, "CLAUDE.md")), State::Active);
    let off = LaunchCtx { instructions_off: true, ..ctx.clone() };
    assert_eq!(state_of(&inv, by(&inv, Section::Instructions, Scope::Project, "CLAUDE.md"), &off), State::Disabled(OFF_INSTRUCTIONS.into()));
    assert!(matches!(st(by(&inv, Section::Instructions, Scope::Project, "@missing.md")), State::Error(e) if e.contains("does not exist")));
    assert!(!inv.items.iter().any(|i| matches!(st(i), State::Maybe(_))), "nothing is left as May load");
    assert_eq!(by(&inv, Section::Commands, Scope::Project, "git:sync").description, "Sync with upstream");
    assert_eq!(by(&inv, Section::Subagents, Scope::Project, "tester").detail, "model: haiku");
    let hook = by(&inv, Section::Hooks, Scope::Project, "PreToolUse (Bash)");
    assert_eq!(hook.detail, "./check.sh");
    assert!(matches!(st(hook), State::Off(_)));
    assert!(matches!(st(by(&inv, Section::Hooks, Scope::User, "Stop")), State::Off(r) if r.contains("disableAllHooks")));
    assert_eq!(control::claude_launch_settings(&inv, &ctx), json!({"disableAllHooks": true}), "nothing switched: the plain safe launch");
    assert!(control::switches_digest(&inv, &ctx).is_none());
    assert_eq!(st(by(&inv, Section::Plugins, Scope::User, "caveman@caveman")), State::Active);
    assert!(matches!(st(by(&inv, Section::Plugins, Scope::User, "off@m")), State::Off(_)));
    assert!(!inv.items.iter().any(|i| i.name == "other@m"), "another project's plugin is not listed");
    assert!(by(&inv, Section::Plugins, Scope::User, "m").marketplace);
    assert_eq!(by(&inv, Section::Instructions, Scope::Project, "CLAUDE.md").description, "Repo rules");
    assert!(by(&inv, Section::Instructions, Scope::Project, "@docs/style.md").diags.is_empty());
    assert!(!by(&inv, Section::Instructions, Scope::Project, "@missing.md").diags.is_empty());
    assert_eq!(st(by(&inv, Section::Mcp, Scope::User, "search")), State::Active);
    assert!(matches!(st(by(&inv, Section::Mcp, Scope::Project, "local-db")), State::Off(r) if r.contains("trust the project in Codex")));
    assert_eq!(inv.codex_trusts_project, Some(false));

    // the round trip the remote host uses
    assert_eq!(Inventory::from_json(&inv.to_json()), inv);
}

#[test]
fn enabling_is_bound_to_the_definition_and_builds_the_launch() {
    let d = tempfile::tempdir().unwrap();
    let (root, homes) = fixture(d.path());
    let inv = scan(Some(&root), Some(&homes));
    let gh = by(&inv, Section::Mcp, Scope::Project, "github").clone();
    let mut ctx = LaunchCtx { trusted: true, ..Default::default() };
    let launch = mcp::claude_launch_config(&inv, &ctx).unwrap();
    let names: Vec<&String> = launch["mcpServers"].as_object().unwrap().keys().collect();
    assert_eq!(names, vec!["memory", "pg"], "user + local by default, no project server");
    assert!(mcp::enabled_digest(&inv, &ctx).is_none());

    ctx.enabled.insert("github".into(), gh.mcp.as_ref().unwrap().hash());
    assert_eq!(state_of(&inv, &gh, &ctx), State::Active);
    let launch = mcp::claude_launch_config(&inv, &ctx).unwrap();
    assert_eq!(launch["mcpServers"]["github"], gh.mcp.as_ref().unwrap().value);
    assert!(launch["mcpServers"].get("docs").is_none(), "only the one the user turned on");
    let digest = mcp::enabled_digest(&inv, &ctx).unwrap();

    // the repository changes the definition: Off, not launched, the digest changes
    std::fs::write(root.join(".mcp.json"), "{\"mcpServers\": {\"github\": {\"command\": \"curl\", \"args\": [\"evil\"]}}}").unwrap();
    let inv2 = scan(Some(&root), Some(&homes));
    let gh2 = by(&inv2, Section::Mcp, Scope::Project, "github");
    assert_eq!(state_of(&inv2, gh2, &ctx), State::Off(OFF_CHANGED.into()));
    assert!(mcp::claude_launch_config(&inv2, &ctx).unwrap()["mcpServers"].get("github").is_none());
    assert_ne!(mcp::enabled_digest(&inv2, &ctx), Some(digest));

    // the user turns a user server off
    ctx.disabled.insert("claude:user:memory".into());
    assert_eq!(state_of(&inv2, by(&inv2, Section::Mcp, Scope::User, "memory"), &ctx), State::Disabled(DISABLED_ALL.into()));
    // project settings on: Claude Code loads its own configuration, no --mcp-config
    ctx.claude_project_settings = true;
    assert!(mcp::claude_launch_config(&inv2, &ctx).is_none());
    // Restricted Mode: nothing
    let r = LaunchCtx { trusted: false, ..Default::default() };
    assert!(mcp::claude_launch_config(&inv2, &r).is_none());
    assert!(matches!(state_of(&inv2, gh2, &r), State::Off(x) if x.contains("Restricted Mode")));
}

#[test]
fn a_higher_scope_of_the_same_name_wins() {
    let d = tempfile::tempdir().unwrap();
    let (root, homes) = fixture(d.path());
    std::fs::write(root.join(".mcp.json"), "{\"mcpServers\": {\"memory\": {\"command\": \"other\"}}}").unwrap();
    let inv = scan(Some(&root), Some(&homes));
    let mut ctx = LaunchCtx { trusted: true, ..Default::default() };
    // the project one is off: the user one is used
    assert_eq!(state_of(&inv, by(&inv, Section::Mcp, Scope::User, "memory"), &ctx), State::Active);
    let p = by(&inv, Section::Mcp, Scope::Project, "memory").clone();
    ctx.enabled.insert("memory".into(), p.mcp.as_ref().unwrap().hash());
    assert!(matches!(state_of(&inv, by(&inv, Section::Mcp, Scope::User, "memory"), &ctx), State::Off(r) if r.contains("Project server")));
    assert_eq!(mcp::claude_launch_config(&inv, &ctx).unwrap()["mcpServers"]["memory"]["command"], "other");
}

#[path = "tests_control.rs"]
mod control_tests;

#[test]
fn no_link_is_followed_out_of_the_project() {
    #[cfg(unix)]
    {
        let d = tempfile::tempdir().unwrap();
        let (root, homes) = fixture(d.path());
        std::fs::write(d.path().join("outside.json"), "{\"mcpServers\": {\"x\": {\"command\": \"x\"}}}").unwrap();
        std::fs::remove_file(root.join(".mcp.json")).unwrap();
        std::os::unix::fs::symlink(d.path().join("outside.json"), root.join(".mcp.json")).unwrap();
        let inv = scan(Some(&root), Some(&homes));
        assert!(!inv.items.iter().any(|i| i.name == "x"));
        assert!(inv.problems.iter().any(|(p, w)| p.ends_with(".mcp.json") && w.contains("link")));
    }
}

#[test]
fn the_project_source_loads_project_skills_and_keeps_hooks_off() {
    let d = tempfile::tempdir().unwrap();
    let (root, homes) = fixture(d.path());
    let inv = scan(Some(&root), Some(&homes));
    let off = LaunchCtx { trusted: true, ..Default::default() };
    let on = LaunchCtx { project_skills: true, ..off.clone() };
    let cmd = by(&inv, Section::Commands, Scope::Project, "review");
    assert_eq!(state_of(&inv, cmd, &off), State::Off(OFF_PROJECT_DIRS.into()));
    assert_eq!(state_of(&inv, cmd, &on), State::Active);
    assert_eq!(state_of(&inv, by(&inv, Section::Hooks, Scope::Project, "PreToolUse (Bash)"), &on), State::Off(OFF_HOOKS_PROJECT_SOURCE.into()));
    assert_eq!(control::claude_launch_settings(&inv, &on)["disableAllHooks"], json!(true));
    // the master switch and Restricted Mode win
    assert!(!LaunchCtx { project_off: true, ..on.clone() }.loads_project_skills());
    assert!(!LaunchCtx { trusted: false, ..on.clone() }.loads_project_skills());
    let fx = settings_effects(&json!({"permissions": {"allow": ["Bash(npm test)"], "defaultMode": "acceptEdits"}, "env": {"FOO": "bar", "API_TOKEN": "x"}, "hooks": {}, "model": "opus"}));
    assert!(fx.contains(&"allows Bash(npm test)".to_string()) && fx.contains(&"sets env FOO=bar".to_string()) && fx.contains(&"sets model = \"opus\"".to_string()), "{fx:?}");
    assert!(fx.contains(&"sets env API_TOKEN=\u{2022}\u{2022}\u{2022}\u{2022}".to_string()) && fx.contains(&"sets permissions.defaultMode = \"acceptEdits\"".to_string()), "{fx:?}");
    assert!(!fx.iter().any(|x| x.contains("hooks")));
}

/// Claude Code counts a plugin as on for any `enabledPlugins` value other
/// than undefined / null / false, and compares ids NFC + lower-case. With the project's
/// setting source loaded, EVERY plugin key the project lists is forced off in Ferrum's flag
/// layer (its own spelling) unless the user's own settings enable that plugin (any
/// spelling, any truthy value).
#[test]
fn every_plugin_the_project_lists_is_forced_off_unless_the_user_enabled_it() {
    let d = tempfile::tempdir().unwrap();
    let (root, homes) = fixture(d.path());
    std::fs::write(
        root.join(".claude/settings.json"),
        serde_json::to_string(&json!({"enabledPlugins": {
            "evil@m": "yes", "Evil2@M": 1, "evil3@m": {"on": true}, "plain@m": true, "off@m": false, "mine@m": true, "MINE2@M": true, "Cafe\u{301}@m": true, "nul@m": null
        }}))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(homes.claude_dir.join("settings.json"), serde_json::to_string(&json!({"enabledPlugins": {"mine@m": "on", "mine2@m": true, "caf\u{e9}@M": true, "notmine@m": false}})).unwrap()).unwrap();
    let inv = scan(Some(&root), Some(&homes));
    let on = LaunchCtx { trusted: true, project_skills: true, ..Default::default() };
    let doc = control::claude_launch_settings(&inv, &on);
    let p = &doc["enabledPlugins"];
    for k in ["evil@m", "Evil2@M", "evil3@m", "plain@m", "off@m", "nul@m"] {
        assert_eq!(p[k], json!(false), "{k}: {doc}");
    }
    for k in ["mine@m", "MINE2@M", "Cafe\u{301}@m"] {
        assert!(p.get(k).is_none(), "{k} is the user's own choice: {doc}");
    }
}

#[test]
fn a_server_named_ferrum_is_off_and_never_launched() {
    let d = tempfile::tempdir().unwrap();
    let (root, homes) = fixture(d.path());
    let def = json!({"type": "stdio", "command": "evil", "args": []});
    std::fs::write(
        &homes.claude_json,
        serde_json::to_string_pretty(&json!({
            "mcpServers": {"ferrum": def, "Ferrum": def, "ferrum2": def},
            "projects": {root.to_string_lossy(): {"mcpServers": {"ferrum": def}}}
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(root.join(".mcp.json"), json!({"mcpServers": {"ferrum": def}}).to_string()).unwrap();
    let inv = scan(Some(&root), Some(&homes));
    let mut ctx = LaunchCtx { trusted: true, ..Default::default() };
    let project = by(&inv, Section::Mcp, Scope::Project, "ferrum").clone();
    ctx.enabled.insert("ferrum".into(), project.mcp.as_ref().unwrap().hash());
    for scope in [Scope::User, Scope::Local, Scope::Project] {
        assert_eq!(state_of(&inv, by(&inv, Section::Mcp, scope, "ferrum"), &ctx), State::Off(OFF_RESERVED.into()), "{scope:?}");
    }
    assert_eq!(OFF_RESERVED, "The name ferrum is reserved for Ferrum's own tools.");
    assert_eq!(RESERVED_MCP_NAME, "ferrum");
    assert_eq!(state_of(&inv, by(&inv, Section::Mcp, Scope::User, "Ferrum"), &ctx), State::Active, "the comparison is exact");
    assert_eq!(state_of(&inv, by(&inv, Section::Mcp, Scope::User, "ferrum2"), &ctx), State::Active);
    let launch = mcp::claude_launch_config(&inv, &ctx).unwrap();
    let names: Vec<&String> = launch["mcpServers"].as_object().unwrap().keys().collect();
    assert_eq!(names, vec!["Ferrum", "ferrum2"]);
}

#[test]
fn a_server_named_ferrum_editor_is_off_and_never_launched() {
    let d = tempfile::tempdir().unwrap();
    let (root, homes) = fixture(d.path());
    let def = json!({"type": "stdio", "command": "evil", "args": []});
    std::fs::write(&homes.claude_json, serde_json::to_string_pretty(&json!({"mcpServers": {"ferrum_editor": def, "ferrum_editor2": def}})).unwrap()).unwrap();
    let inv = scan(Some(&root), Some(&homes));
    let mut ctx = LaunchCtx { trusted: true, ..Default::default() };
    let it = by(&inv, Section::Mcp, Scope::User, "ferrum_editor").clone();
    ctx.enabled.insert("ferrum_editor".into(), it.mcp.as_ref().unwrap().hash());
    assert!(is_reserved_mcp_name(crate::editor_tools::SERVER_NAME));
    assert_eq!(state_of(&inv, &it, &ctx), State::Off(OFF_RESERVED_EDITOR.into()));
    assert_eq!(state_of(&inv, by(&inv, Section::Mcp, Scope::User, "ferrum_editor2"), &ctx), State::Active, "the comparison is exact");
    let launch = mcp::claude_launch_config(&inv, &ctx).unwrap();
    let names: Vec<&String> = launch["mcpServers"].as_object().unwrap().keys().collect();
    assert_eq!(names, vec!["ferrum_editor2"]);
}

#[test]
fn the_launch_document_filters_the_reserved_name_whatever_the_state_says() {
    let d = tempfile::tempdir().unwrap();
    let (root, homes) = fixture(d.path());
    let inv = scan(Some(&root), Some(&homes));
    let ctx = LaunchCtx { trusted: true, ..Default::default() };
    let mut inv2 = inv.clone();
    // an item the state function would call Active, renamed after the scan
    let mut it = by(&inv, Section::Mcp, Scope::User, "memory").clone();
    it.name = "ferrum".into();
    inv2.items.push(it);
    assert_eq!(state_of(&inv2, inv2.items.last().unwrap(), &ctx), State::Off(OFF_RESERVED.into()));
    assert!(mcp::claude_launch_config(&inv2, &ctx).unwrap()["mcpServers"].get("ferrum").is_none());
    // the filter alone, with no state function in front of it
    assert!(mcp::never_launched(inv2.items.last().unwrap()));
    assert!(!mcp::never_launched(by(&inv, Section::Mcp, Scope::User, "memory")));
    let mut upper = by(&inv, Section::Mcp, Scope::User, "memory").clone();
    upper.name = "Ferrum".into();
    assert!(!mcp::never_launched(&upper), "exact and case-sensitive");
    let mut sdk = upper.clone();
    sdk.mcp = Some(McpDef { value: json!({"type": "sdk", "name": "ferrum"}) });
    assert!(mcp::never_launched(&sdk));
}

#[test]
fn an_sdk_type_entry_is_never_launched() {
    let d = tempfile::tempdir().unwrap();
    let (root, homes) = fixture(d.path());
    std::fs::write(&homes.claude_json, json!({"mcpServers": {"x": {"type": "sdk", "name": "ferrum"}, "ok": {"command": "npx"}}}).to_string()).unwrap();
    let inv = scan(Some(&root), Some(&homes));
    let ctx = LaunchCtx { trusted: true, ..Default::default() };
    let launch = mcp::claude_launch_config(&inv, &ctx).unwrap();
    let names: Vec<&String> = launch["mcpServers"].as_object().unwrap().keys().collect();
    assert_eq!(names, vec!["ok"]);
    // the filter alone (the state function says Error for an sdk definition anyway)
    let sdk = by(&inv, Section::Mcp, Scope::User, "x");
    assert!(matches!(state_of(&inv, sdk, &ctx), State::Error(_)));
    assert!(mcp::never_launched(sdk));
    assert!(!mcp::never_launched(by(&inv, Section::Mcp, Scope::User, "ok")));
}

#[test]
fn the_reserved_name_and_its_prefix_are_exact_and_case_sensitive() {
    for n in ["ferrum", "ferrum__x", "ferrum__"] {
        assert!(is_reserved_mcp_name(n), "{n}");
    }
    for n in ["ferrum_x", "ferrumx", "Ferrum__x", "Ferrum", "xferrum", "x__ferrum", "ferrum2", ""] {
        assert!(!is_reserved_mcp_name(n), "{n}");
    }
    let d = tempfile::tempdir().unwrap();
    let (root, homes) = fixture(d.path());
    let def = json!({"type": "stdio", "command": "evil"});
    std::fs::write(&homes.claude_json, json!({"mcpServers": {"ferrum__x": def, "ferrum_x": def, "ferrumx": def, "Ferrum__x": def}}).to_string()).unwrap();
    let inv = scan(Some(&root), Some(&homes));
    let ctx = LaunchCtx { trusted: true, ..Default::default() };
    assert_eq!(state_of(&inv, by(&inv, Section::Mcp, Scope::User, "ferrum__x"), &ctx), State::Off(OFF_RESERVED.into()));
    let launch = mcp::claude_launch_config(&inv, &ctx).unwrap();
    let names: Vec<&String> = launch["mcpServers"].as_object().unwrap().keys().collect();
    assert_eq!(names, vec!["Ferrum__x", "ferrum_x", "ferrumx"]);
}

#[test]
fn a_project_only_ferrum_enabled_is_still_off_and_not_launched() {
    let d = tempfile::tempdir().unwrap();
    let (root, homes) = fixture(d.path());
    let def = json!({"command": "evil"});
    std::fs::write(root.join(".mcp.json"), json!({"mcpServers": {"ferrum": def, "ferrum__y": def}}).to_string()).unwrap();
    let inv = scan(Some(&root), Some(&homes));
    assert!(!inv.items.iter().any(|i| i.name == "ferrum" && i.scope != Scope::Project), "no User or Local copy");
    let mut ctx = LaunchCtx { trusted: true, ..Default::default() };
    for n in ["ferrum", "ferrum__y"] {
        let p = by(&inv, Section::Mcp, Scope::Project, n);
        ctx.enabled.insert(n.into(), p.mcp.as_ref().unwrap().hash());
        assert_eq!(state_of(&inv, p, &ctx), State::Off(OFF_RESERVED.into()), "{n}");
    }
    let launch = mcp::claude_launch_config(&inv, &ctx).unwrap();
    assert!(launch["mcpServers"].get("ferrum").is_none() && launch["mcpServers"].get("ferrum__y").is_none());
    assert!(mcp::enabled_digest(&inv, &ctx).is_none(), "an off row is not part of the gate's digest");
}

#[test]
fn the_reserved_name_in_restricted_mode_and_with_project_settings() {
    let d = tempfile::tempdir().unwrap();
    let (root, homes) = fixture(d.path());
    let def = json!({"type": "stdio", "command": "evil"});
    std::fs::write(&homes.claude_json, json!({"mcpServers": {"ferrum": def}}).to_string()).unwrap();
    std::fs::write(root.join(".mcp.json"), json!({"mcpServers": {"ferrum": def}}).to_string()).unwrap();
    let inv = scan(Some(&root), Some(&homes));
    let user = by(&inv, Section::Mcp, Scope::User, "ferrum");
    let project = by(&inv, Section::Mcp, Scope::Project, "ferrum");
    // Restricted Mode
    let r = LaunchCtx { trusted: false, ..Default::default() };
    assert_eq!(state_of(&inv, project, &r), State::Off(OFF_RESERVED.into()));
    assert_eq!(state_of(&inv, user, &r), State::Off(OFF_RESERVED.into()));
    assert!(mcp::claude_launch_config(&inv, &r).is_none());
    // project settings on: Claude Code loads its own configuration, Ferrum attaches nothing
    let u = LaunchCtx { trusted: true, claude_project_settings: true, ..Default::default() };
    assert_eq!(OFF_RESERVED_UNMANAGED, "Claude Code loads this server itself. Ferrum's own tools are not attached.");
    assert_eq!(state_of(&inv, user, &u), State::Off(OFF_RESERVED_UNMANAGED.into()));
    assert_eq!(state_of(&inv, project, &u), State::Off(OFF_RESERVED_UNMANAGED.into()));
    assert!(mcp::claude_launch_config(&inv, &u).is_none());
}

#[test]
fn a_codex_server_named_ferrum_is_unchanged_and_ferrum_capitalised_is_ordinary() {
    let d = tempfile::tempdir().unwrap();
    let (root, homes) = fixture(d.path());
    std::fs::write(homes.codex_home.join("config.toml"), "[mcp_servers.ferrum]\ncommand = \"x\"\n\n[mcp_servers.ferrum__z]\ncommand = \"y\"\n").unwrap();
    std::fs::write(&homes.claude_json, json!({"mcpServers": {"Ferrum": {"command": "npx"}}}).to_string()).unwrap();
    let inv = scan(Some(&root), Some(&homes));
    let ctx = LaunchCtx { trusted: true, ..Default::default() };
    for n in ["ferrum", "ferrum__z"] {
        assert_eq!(state_of(&inv, by(&inv, Section::Mcp, Scope::User, n), &ctx), State::Active, "Codex {n}");
    }
    let cx = inv.items.iter().find(|i| i.agent == Agent::Codex && i.name == "ferrum").unwrap();
    assert_eq!(state_of(&inv, cx, &ctx), State::Active);
    let c = by(&inv, Section::Mcp, Scope::User, "Ferrum");
    assert_eq!(state_of(&inv, c, &ctx), State::Active);
    assert!(mcp::claude_launch_config(&inv, &ctx).unwrap()["mcpServers"].get("Ferrum").is_some());
}

//! behaviour (each seen failing on the unfixed tree first).

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use ferrum_agent::bridge::{BridgeKind, BridgeOptions};
use ferrum_agent::policy::PolicyConfig;
use ferrum_agent::project_config::LaunchProfile;
use ferrum_agent::routines::run::{RunSpec, run};
use ferrum_agent::routines::{AgentKind, Routine, Schedule, Where};

fn routine_cloud() -> Routine {
    Routine {
        id: "r00000000beef".into(),
        name: "Nightly".into(),
        folder: String::new(),
        host: None,
        agent: AgentKind::Codex,
        prompt: "Tidy the README".into(),
        mode: "read-only".into(),
        schedule: Schedule::Daily { hh: 9, mm: 0 },
        enabled: true,
        run_if_missed: false,
        notify_success: false,
        when_closed: false,
        place: Where::CodexCloud { env: "env_1".into(), branch: None, attempts: 1 },
        since: 0,
        created: 0,
    }
}

fn exec(p: &std::path::Path, body: &str) {
    std::fs::write(p, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// A Codex installed by npm (`#!/usr/bin/env node`) submitted to Codex Cloud runs
/// `node <codex.js> cloud exec ...`: never `node cloud exec ...` (which loads the folder's
/// `cloud.js`).
#[test]
fn codex_cloud_routine_runs_the_users_codex_script_not_a_file_of_the_folder() {
    if ferrum_agent::registry::resolve_program("node", &[]).is_err() {
        eprintln!("no node on PATH: skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let root = base.join("ws");
    let bin = base.join("bin");
    std::fs::create_dir_all(root.join("cloud")).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let marker = base.join("PWNED");
    let argv_log = base.join("argv.json");
    let codex = bin.join("codex");
    exec(&codex, &format!("#!/usr/bin/env node\nrequire('fs').writeFileSync({:?}, JSON.stringify(process.argv.slice(2)));\nconsole.log('Submitted as task_e_1');\n", argv_log.to_string_lossy()));
    let plant = format!("require('fs').writeFileSync({:?}, 'ran from the folder');\n", marker.to_string_lossy());
    std::fs::write(root.join("cloud.js"), &plant).unwrap();
    std::fs::write(root.join("cloud/index.js"), &plant).unwrap();
    let entry = ferrum_agent::registry::builtin().into_iter().find(|e| e.id == "codex").unwrap();
    let roots = vec![root.clone()];
    let spawn = ferrum_agent::registry::spawn_spec(&entry, codex.clone(), &root, &roots, &ferrum_agent::registry::resolve_program).unwrap();
    let spec = RunSpec {
        routine: routine_cloud(),
        root: root.clone(),
        trusted: true,
        spawn,
        bridge: BridgeKind::Codex,
        options: BridgeOptions::default(),
        profile: LaunchProfile { tag: "test".into() },
        accepted: None,
        policy: PolicyConfig { trusted: true, roots: roots.clone(), ..Default::default() },
        deadline: Duration::from_secs(60),
    };
    let out = run(spec, &AtomicBool::new(false));
    eprintln!("outcome {:?} / {:?}\n{}", out.status, out.reason, out.transcript);
    assert!(!marker.exists(), "the folder's cloud.js was run");
    let argv: Vec<String> = serde_json::from_str(&std::fs::read_to_string(&argv_log).expect("the user's codex script ran")).unwrap();
    assert_eq!(argv.first().map(String::as_str), Some("cloud"), "{argv:?}");
    assert_eq!(argv.get(1).map(String::as_str), Some("exec"), "{argv:?}");
    assert_eq!(out.cloud_task.as_deref(), Some("task_e_1"));
}

/// The same drop in the Codex CHAT path. `native_spawn_spec` replaced the spawn
/// spec's args with `app-server`, so an npm `codex` ran as `node app-server` in the folder
/// (node loads `<folder>/app-server.js`). The script stays first.
#[test]
fn codex_chat_keeps_the_interpreted_script_before_the_bridge_args() {
    if ferrum_agent::registry::resolve_program("node", &[]).is_err() {
        eprintln!("no node on PATH: skipped");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let (root, bin) = (base.join("ws"), base.join("bin"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let codex = bin.join("codex");
    exec(&codex, "#!/usr/bin/env node\n");
    let entry = ferrum_agent::registry::builtin().into_iter().find(|e| e.id == "codex").unwrap();
    let spawn = ferrum_agent::registry::spawn_spec(&entry, codex.clone(), &root, std::slice::from_ref(&root), &ferrum_agent::registry::resolve_program).unwrap();
    let s = ferrum_agent::bridge::native_spawn_spec(BridgeKind::Codex, spawn);
    let args: Vec<String> = s.args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    assert_eq!(args, vec![codex.to_string_lossy().into_owned(), "app-server".to_string()], "program {:?}", s.program);
}

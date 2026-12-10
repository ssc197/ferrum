//! The Vault address of a chat's Claude Code process:
//! `_meta.ferrum.vaultEnv` of `session/new` becomes the environment of every `claude`
//! of that session, only in its exact shape and only with the safe launch; the seam passes
//! no value of its template (inherited or set) and none to a remote host yet; a `Bash`
//! request naming the variable is asked like any other. Pure, except the seam tests (a
//! spawner that records what it was asked to start and starts nothing).

use std::sync::Mutex;

use super::*;
use crate::launchguard::VAULT_URL_VAR;

/// A token of the exact shape (43 base64url characters).
const T43: &str = "Az09-_bcdefghijklmnopqrstuvwxyzABCDEFGHIJKL";

fn url() -> String {
    format!("http://127.0.0.1:49731/k/{T43}")
}

fn cfg() -> ClaudeConfig {
    let f = CliFeatures { ask_mode_value: "manual".into(), detected: true, ..Default::default() };
    ClaudeConfig::new("/opt/bin/claude".into(), f, 42)
}

fn meta(pairs: Value) -> Value {
    json!({ "ferrum": { "vaultEnv": pairs } })
}

fn values(out: &[ClaudeOut]) -> Vec<Value> {
    out.iter().filter_map(|o| if let ClaudeOut::ToClient(v) = o { Some(v.clone()) } else { None }).collect()
}

fn spawns(out: &[ClaudeOut]) -> Vec<(ChildId, LaunchSpec)> {
    out.iter().filter_map(|o| if let ClaudeOut::Spawn { child, spec } = o { Some((*child, spec.clone())) } else { None }).collect()
}

fn init_rid(out: &[ClaudeOut]) -> String {
    out.iter()
        .filter_map(|o| if let ClaudeOut::ToChild { line, .. } = o { serde_json::from_str::<Value>(line).ok() } else { None })
        .find(|l| l["request"]["subtype"] == "initialize")
        .and_then(|l| l["request_id"].as_str().map(str::to_string))
        .expect("an initialize control request")
}

fn bridge(c: ClaudeConfig) -> ClaudeBridge {
    let mut b = ClaudeBridge::new(c);
    b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    b
}

/// `session/new` (request `id`) with `meta` as `_meta`: the child it starts, its launch and
/// the session id.
fn new_session(b: &mut ClaudeBridge, id: i64, meta: Option<Value>) -> (ChildId, LaunchSpec, String, Vec<ClaudeOut>) {
    let mut p = json!({"cwd":"/w","mcpServers":[]});
    if let Some(m) = meta {
        p["_meta"] = m;
    }
    let out = b.on_client(json!({"jsonrpc":"2.0","id":id,"method":"session/new","params":p}));
    let (child, spec) = spawns(&out).pop().expect("spawned");
    let a: Vec<String> = spec.args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    let sid = a[a.iter().position(|x| x == "--session-id").unwrap() + 1].clone();
    (child, spec, sid, out)
}

/// The CLI answers its `initialize`: the session is ready.
fn ready(b: &mut ClaudeBridge, child: ChildId, out: &[ClaudeOut]) -> Vec<ClaudeOut> {
    let rid = init_rid(out);
    b.on_child_line(child, &json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{"models":[],"commands":[]}}}).to_string())
}

fn the_pair() -> Vec<(OsString, OsString)> {
    vec![(VAULT_URL_VAR.into(), url().into())]
}

#[test]
fn the_session_s_children_get_the_variable_and_only_a_loopback_address() {
    let mut b = bridge(cfg());
    let (child, spec, sid, out) = new_session(&mut b, 2, Some(meta(json!([[VAULT_URL_VAR, url()]]))));
    assert_eq!(spec.env, the_pair(), "the session's process gets the address");
    ready(&mut b, child, &out);
    // a turn, the process exits, the next prompt resumes it: the new process gets it too
    b.on_client(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"text","text":"hi"}]}}));
    b.on_child_line(child, &json!({"type":"result","subtype":"success","is_error":false}).to_string());
    b.on_child_exit(child, Some(0));
    let out = b.on_client(json!({"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"text","text":"again"}]}}));
    let (child2, spec2) = spawns(&out).pop().expect("started again");
    assert_ne!(child2, child);
    assert!(spec2.args.iter().any(|a| a == "--resume"), "a resume: {:?}", spec2.args);
    assert_eq!(spec2.env, the_pair(), "every start of the session's claude gets it");
    // another chat of the connection, given nothing, gets nothing
    let (_, other, _, _) = new_session(&mut b, 5, None);
    assert!(other.env.is_empty(), "{other:?}");
    // a chat of a past conversation (session/resume) with the address gets it
    let out = b.on_client(json!({"jsonrpc":"2.0","id":6,"method":"session/resume","params":{"sessionId":"11111111-2222-4333-8444-555555555555","cwd":"/w","_meta":meta(json!([[VAULT_URL_VAR, url()]]))}}));
    let (_, resumed) = spawns(&out).pop().expect("spawned");
    assert_eq!(resumed.env, the_pair());
    // without Claude Code's safe launch (project settings could pre-allow `curl`): nothing
    for c in [
        { let mut c = cfg(); c.limits.user_settings_only = false; c },
        { let mut c = cfg(); c.features.strict_mcp_config = false; c.limits.user_settings_only = true; c },
    ] {
        let mut b = bridge(c);
        let p = json!({"cwd":"/w","mcpServers":[],"_meta":meta(json!([[VAULT_URL_VAR, url()]]))});
        let out = b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":p}));
        for (_, s) in spawns(&out) {
            assert!(s.env.is_empty(), "{s:?}");
        }
    }
    // what is shown of a launch never holds the address
    let shown = format!("{:?} {:?}", spec, VaultEnv(the_pair()));
    assert!(!shown.contains(T43) && !shown.contains("127.0.0.1"), "{shown}");
    assert!(shown.contains(VAULT_URL_VAR), "the name is shown: {shown}");
}

/// In the bridge too: a launch with the project's setting source
/// (`--setting-sources user,project`, the folder's "Load this project's skills") never gets the
/// address, whatever the app sent (a project file could pre-allow `curl`).
#[test]
fn a_launch_with_the_project_s_settings_gets_no_variable() {
    let mut c = cfg();
    c.limits.project_source = true;
    let mut b = bridge(c);
    let p = json!({"cwd":"/w","mcpServers":[],"_meta":meta(json!([[VAULT_URL_VAR, url()]]))});
    let out = b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":p}));
    let started = spawns(&out);
    assert!(!started.is_empty(), "a process was started");
    for (_, s) in started {
        assert!(s.args.iter().any(|a| a == "user,project"), "{:?}", s.args);
        assert!(s.env.is_empty(), "{s:?}");
    }
}

#[test]
fn a_value_that_is_not_the_exact_shape_sets_nothing() {
    let t42 = &T43[..42];
    let bad = [
        json!([[VAULT_URL_VAR, format!("https://127.0.0.1:49731/k/{T43}")]]),
        json!([[VAULT_URL_VAR, format!("http://localhost:49731/k/{T43}")]]),
        json!([[VAULT_URL_VAR, format!("http://10.0.0.2:49731/k/{T43}")]]),
        json!([[VAULT_URL_VAR, format!("http://127.0.0.1:49731/k/{t42}")]]),
        json!([[VAULT_URL_VAR, format!("http://127.0.0.1:49731/k/{T43}/staging-api")]]),
        json!([[VAULT_URL_VAR, url()], [VAULT_URL_VAR, url()]]),
        json!([[VAULT_URL_VAR, url()], ["OTHER", "x"]]),
        json!([["FERRUM_VAULT", url()]]),
        json!([["ferrum_vault_url", url()]]),
        json!([["LD_PRELOAD", url()]]),
        json!([[VAULT_URL_VAR, url(), "third"]]),
        json!([[VAULT_URL_VAR]]),
        json!([[VAULT_URL_VAR, 7]]),
        json!({ VAULT_URL_VAR: url() }),
        json!(url()),
        json!([]),
        json!(null),
    ];
    for pairs in bad {
        assert!(vault_env(&meta(pairs.clone())).is_empty(), "{pairs}");
        let mut b = bridge(cfg());
        let (_, spec, _, _) = new_session(&mut b, 2, Some(meta(pairs.clone())));
        assert!(spec.env.is_empty(), "{pairs}: {spec:?}");
    }
    assert!(vault_env(&json!({})).is_empty());
    assert!(vault_env(&json!({"ferrum": {}})).is_empty());
    assert_eq!(vault_env(&meta(json!([[VAULT_URL_VAR, url()]]))), the_pair());
}

/// What an inherited (or a template's) `FERRUM_VAULT_URL` would be: of the exact shape, so
/// only the rule "never inherited" keeps it out.
const STALE: &str = "http://127.0.0.1:1111/k/ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ";

/// Records the spawn specs the seam asks for; starts nothing.
struct Record(Arc<Mutex<Vec<crate::transport::SpawnSpec>>>);

impl crate::hostops::Spawner for Record {
    fn spawn(&self, spec: &crate::transport::SpawnSpec, _: Option<&crate::project_config::SpawnGate>, _: &dyn Fn() -> bool) -> Result<crate::transport::Transport, crate::hostops::SpawnError> {
        self.0.lock().unwrap().push(spec.clone());
        Err(crate::hostops::SpawnError::Failed("no process in this test".into()))
    }
    fn write_private(&self, name: &str, _: &str) -> Result<PathBuf, String> {
        Ok(PathBuf::from("/private").join(name))
    }
    fn remove_private(&self, _: &str) {}
}

/// The spawn spec the seam builds for one `session/new` with `meta`, from a template of
/// `target` whose own environment holds [`STALE`].
fn seam_spawn(target: crate::transport::SpawnTarget, meta: Option<Value>) -> crate::transport::SpawnSpec {
    use std::io::{BufRead, Write};
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut c = cfg();
    c.spawner = Arc::new(Record(seen.clone()));
    let template = crate::transport::SpawnSpec {
        program: "/opt/bin/claude".into(),
        args: Vec::new(),
        env: crate::transport::EnvSpec { inherit: true, set: vec![(VAULT_URL_VAR.into(), STALE.into()), ("KEEP".into(), "1".into())], remove: Vec::new() },
        cwd: "/w".into(),
        target,
        reaper: None,
        chosen_modes: Vec::new(),
    };
    let (mut t, _) = seam::transport(template, c, false, seam::MAX_CHILD_LINE).unwrap();
    let mut p = json!({"cwd":"/w","mcpServers":[]});
    if let Some(m) = meta {
        p["_meta"] = m;
    }
    t.writer.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1}}\n").unwrap();
    t.writer.write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":p})).as_bytes()).unwrap();
    t.writer.flush().unwrap();
    let mut r = std::io::BufReader::new(t.reader);
    let mut line = String::new();
    loop {
        line.clear();
        assert!(r.read_line(&mut line).unwrap() > 0, "the session/new is answered");
        let v: Value = serde_json::from_str(&line).unwrap();
        if v["id"] == 2 {
            break;
        }
    }
    let specs = seen.lock().unwrap().clone();
    assert_eq!(specs.len(), 1, "one spawn asked for");
    specs.into_iter().next().unwrap()
}

fn vault_values(spec: &crate::transport::SpawnSpec) -> Vec<OsString> {
    spec.env.set.iter().filter(|(k, _)| crate::launchguard::is_vault_url_var(k)).map(|(_, v)| v.clone()).collect()
}

#[test]
fn an_inherited_variable_never_reaches_a_child() {
    use crate::transport::SpawnTarget;
    // with no value of its own the child gets none: not the template's, and the process's own
    // environment is cleared of it by the spawn (`transport::vault_env_of`)
    let spec = seam_spawn(SpawnTarget::Local, None);
    assert!(vault_values(&spec).is_empty(), "{spec:?}");
    assert!(spec.env.set.iter().any(|(k, v)| k == "KEEP" && v == "1"), "the template's other variables stay");
    assert_eq!(crate::transport::vault_env_of(&spec.env), None, "the spawn removes an inherited value");
    // with its own value: that one only
    let spec = seam_spawn(SpawnTarget::Local, Some(meta(json!([[VAULT_URL_VAR, url()]]))));
    assert_eq!(vault_values(&spec), [OsString::from(url())], "{spec:?}");
    assert_eq!(crate::transport::vault_env_of(&spec.env), Some(OsString::from(url())));
    // what the spawn decides: the last value of the spec's own, in its exact shape; never the
    // process's (`inherit` does not matter)
    let env = |set: Vec<(&str, &str)>| crate::transport::EnvSpec { inherit: true, set: set.into_iter().map(|(k, v)| (k.into(), v.into())).collect(), remove: vec![VAULT_URL_VAR.into()] };
    assert_eq!(crate::transport::vault_env_of(&env(vec![])), None);
    assert_eq!(crate::transport::vault_env_of(&env(vec![("ferrum_vault_url", STALE)])), Some(OsString::from(STALE)));
    assert_eq!(crate::transport::vault_env_of(&env(vec![(VAULT_URL_VAR, "http://localhost:1/k/x")])), None);
    assert_eq!(crate::transport::vault_env_of(&env(vec![(VAULT_URL_VAR, STALE), (VAULT_URL_VAR, "bad")])), None);
}

/// A remote host's `claude` used to get no address (and no template value), whatever the
/// session was given. (It now gets
/// the session's own address, as a local one does; the remote spawner and the server pass it
/// only for the relay's port. Never a template value.)
#[test]
fn a_remote_launch_gets_no_variable_in_this_task() {
    let remote = crate::transport::SpawnTarget::Remote { host: "wsl:Ubuntu".into() };
    let spec = seam_spawn(remote.clone(), Some(meta(json!([[VAULT_URL_VAR, url()]]))));
    assert_eq!(vault_values(&spec), [OsString::from(url())], "{spec:?}"); // (the session's address reaches the remote spawner, which filters it by the relay's port)
    let spec = seam_spawn(remote, None);
    assert!(vault_values(&spec).is_empty(), "{spec:?}");
}

#[test]
fn an_inline_session_gets_no_variable_and_no_note() {
    let mut b = bridge(cfg());
    let m = json!({ "ferrum": { "purpose": "inline", "vaultEnv": [[VAULT_URL_VAR, url()]] } });
    let (_, spec, _, _) = new_session(&mut b, 2, Some(m));
    assert!(spec.env.is_empty(), "{spec:?}");
    assert!(!spec.args.iter().any(|a| a.to_string_lossy().contains("--append-system-prompt")), "no note: {:?}", spec.args);
    assert!(vault_env(&json!({ "ferrum": { "purpose": "inline", "vaultEnv": [[VAULT_URL_VAR, url()]] } })).is_empty());
}

/// One `Bash` request of the CLI, its card and the user's Allow: everything the bridge sent.
fn bash_flow(command: &str) -> String {
    let mut b = bridge(cfg());
    let (child, _, sid, out) = new_session(&mut b, 2, Some(meta(json!([[VAULT_URL_VAR, url()]]))));
    let mut all = ready(&mut b, child, &out);
    all.extend(b.on_client(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"text","text":"read it"}]}})));
    all.extend(b.on_child_line(child, &json!({"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","id":"toolu_b1","name":"Bash","input":{"command":command}}]},"parent_tool_use_id":null}).to_string()));
    let ask = json!({"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":command},"tool_use_id":"toolu_b1",
        "permission_suggestions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"curl:*"}],"behavior":"allow","destination":"session"}]}});
    let out = b.on_child_line(child, &ask.to_string());
    let perm = values(&out).into_iter().find(|v| v["method"] == "session/request_permission").unwrap_or_else(|| panic!("the user is asked: {out:?}"));
    assert!(
        !out.iter().any(|o| matches!(o, ClaudeOut::ToChild { line, .. } if line.contains("control_response"))),
        "nothing is answered before the user: {out:?}"
    );
    all.extend(out);
    let allow = perm["params"]["options"].as_array().unwrap().iter().find(|o| o["kind"] == "allow_once").unwrap()["optionId"].clone();
    all.extend(b.on_client(json!({"jsonrpc":"2.0","id":perm["id"].clone(),"result":{"outcome":{"outcome":"selected","optionId":allow}}})));
    // a second request after an Allow is asked again (nothing was remembered for it)
    let ask2 = json!({"type":"control_request","request_id":"r2","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":command},"tool_use_id":"toolu_b2"}});
    let out = b.on_child_line(child, &ask2.to_string());
    assert!(values(&out).iter().any(|v| v["method"] == "session/request_permission"), "asked again: {out:?}");
    all.extend(out);
    format!("{all:?}")
}

#[test]
fn a_bash_command_naming_the_variable_is_asked_like_any_other() {
    // no quotes or escapes: the command's text is the same in every form it is shown
    let vault = "curl -sS $FERRUM_VAULT_URL/staging-api/jobs/runs";
    let plain = "curl -sS https://api.example.invalid/jobs/runs";
    let a = bash_flow(vault);
    let b = bash_flow(plain);
    assert!(a.contains(vault) && b.contains(plain));
    assert_eq!(a.replace(vault, "<cmd>"), b.replace(plain, "<cmd>"));
}

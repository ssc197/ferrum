//! Names, references, template validation, instances, folders.

use ferrum_vault::model::*;

fn loremapi() -> Template {
    serde_json::from_str(
        r#"{
  "name": "loremapi",
  "description": "Prompt management",
  "base_url": "https://cloud.loremapi.example",
  "has_projects": true,
  "environments": [
    {"name": "stage", "protected": false, "reads": "allow", "base_url": null},
    {"name": "tst",   "protected": false, "reads": "allow", "base_url": null},
    {"name": "prod",  "protected": true,  "reads": "ask",   "base_url": null}
  ],
  "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key",
           "username_is_secret": true},
  "methods": ["GET", "HEAD", "POST", "PATCH"],
  "read_posts": [],
  "fixed_headers": {},
  "agent_headers": [],
  "test": {"method": "GET", "path": "/api/public/projects", "expect": "200-299"},
  "limits": {"per_second": 5, "concurrent": 4, "timeout_secs": 30},
  "notes": "Never delete.",
  "openapi": {"source": "https://x/openapi.yml", "fetched": "2026-12-01T10:00:00Z",
              "sha256": "ab", "operations": 212},
  "allow_http": false,
  "allow_encoded_slash": false,
  "ca_file": null,
  "log_bodies": false,
  "log_query_values": false,
  "allow_in_routines": false,
  "vars": ["region"],
  "future_member": {"kept": true}
}"#,
    )
    .unwrap()
}

#[test]
fn name_grammar_table() {
    let template = [
        ("loremapi", true),
        ("a", true),
        ("orders-api", true),
        ("a1", true),
        ("1a", false),
        ("-a", false),
        ("A", false),
        ("a_b", false),
        ("", false),
        (&"a".repeat(32), true),
        (&"a".repeat(33), false),
        ("é", false),
    ];
    for (n, ok) in template {
        assert_eq!(check_template_name(n).is_ok(), ok, "template {n:?}");
    }
    let project = [
        ("catalog", true),
        ("0day", true),
        ("a.b_c-d", true),
        (".", false),
        ("..", false),
        (".hidden", false),
        ("_x", false),
        ("Catalog", false),
        ("a/b", false),
        ("a b", false),
        (&"a".repeat(64), true),
        (&"a".repeat(65), false),
        ("", false),
    ];
    for (n, ok) in project {
        assert_eq!(check_project_name(n).is_ok(), ok, "project {n:?}");
    }
    let env = [("stage", true), ("prod-2", true), ("2prod", false), ("Prod", false), ("pr.od", false), ("", false)];
    for (n, ok) in env {
        assert_eq!(check_environment_name(n).is_ok(), ok, "env {n:?}");
    }
}

#[test]
fn reference_grammar_table() {
    type Parts<'a> = Option<(&'a str, Option<&'a str>, &'a str)>;
    let table: &[(&str, Parts)] = &[
        ("loremapi/catalog/stage", Some(("loremapi", Some("catalog"), "stage"))),
        ("stripe/live", Some(("stripe", None, "live"))),
        ("loremapi/catalog.v2/stage", Some(("loremapi", Some("catalog.v2"), "stage"))),
        ("loremapi/Catalog/stage", None),
        ("loremapi/catalog/stage/x", None),
        ("loremapi", None),
        ("loremapi//stage", None),
        ("loremapi/../stage", None),
        ("loremapi/./stage", None),
        ("/catalog/stage", None),
        ("loremapi/catalog/", None),
        ("loremapi/catalog/stage ", None),
        ("LOREMAPI/catalog/stage", None),
        ("loremapi/catalog/2stage", None),
    ];
    for (s, want) in table {
        let got = Reference::parse(s);
        match want {
            None => assert!(got.is_err(), "{s:?} parsed as {got:?}"),
            Some((t, p, e)) => {
                let r = got.unwrap_or_else(|err| panic!("{s:?}: {err}"));
                assert_eq!(r.template, *t);
                assert_eq!(r.project.as_deref(), *p);
                assert_eq!(r.environment, *e);
                assert_eq!(r.to_string(), *s);
            }
        }
    }
}

#[test]
fn normalisation() {
    assert_eq!(normalise_name("Catalog"), "catalog");
    assert_eq!(normalise_name("Big Catalog_2"), "big-catalog-2");
    assert_eq!(normalise_name("  TST "), "tst");
}

#[test]
fn template_validates_and_keeps_unknown_members() {
    let t = loremapi();
    t.validate().unwrap();
    assert_eq!(t.secret_fields(), vec!["public_key", "secret_key"]);
    assert!(t.plain_fields().is_empty());
    assert!(t.environment("prod").unwrap().protected);
    let back = serde_json::to_value(&t).unwrap();
    assert_eq!(back["future_member"]["kept"], true);
    assert_eq!(back["auth"]["scheme"], "basic");
    assert_eq!(back["auth"]["username"], "public_key");
}

#[test]
fn template_defaults() {
    let t: Template = serde_json::from_str(
        r#"{"name": "stripe", "base_url": "https://api.stripe.com", "environments": [{"name": "test"}, {"name": "live", "protected": true}], "auth": {"scheme": "bearer"}}"#,
    )
    .unwrap();
    t.validate().unwrap();
    // Reads default to ask.
    assert!(t.environments.iter().all(|e| e.reads == Reads::Ask));
    assert_eq!(t.methods, vec!["GET", "HEAD", "POST", "PUT", "PATCH"]);
    assert!(!t.has_projects);
    assert_eq!(t.secret_fields(), vec!["token"]);
    assert_eq!(t.limits, Limits { per_second: 5, concurrent: 4, timeout_secs: 30 });
}

#[test]
fn template_validation_refusals() {
    type Mutation = Box<dyn Fn(&mut Template)>;
    let cases: Vec<(&str, Mutation)> = vec![
        ("reserved name", Box::new(|t| t.name = "ferrum".into())),
        ("reserved name mcp", Box::new(|t| t.name = "mcp".into())),
        ("bad name", Box::new(|t| t.name = "Lang".into())),
        ("long description", Box::new(|t| t.description = "x".repeat(201))),
        ("multi-line description", Box::new(|t| t.description = "a\nb".into())),
        ("no environments", Box::new(|t| t.environments.clear())),
        ("duplicate environment", Box::new(|t| t.environments[1].name = "stage".into())),
        ("bad environment", Box::new(|t| t.environments[1].name = "TST".into())),
        (
            "17 environments",
            Box::new(|t| {
                t.environments = (0..17).map(|i| Environment::new(&format!("e{i}"))).collect();
            }),
        ),
        ("unknown method", Box::new(|t| t.methods.push("TRACE".into()))),
        ("lower-case method", Box::new(|t| t.methods = vec!["get".into()])),
        ("no base url", Box::new(|t| t.base_url = String::new())),
        ("ftp base url", Box::new(|t| t.base_url = "ftp://x".into())),
        ("forbidden fixed header", Box::new(|t| {
            t.fixed_headers.insert("Host".into(), "x".into());
        })),
        ("forbidden fixed header proxy", Box::new(|t| {
            t.fixed_headers.insert("Proxy-Authorization".into(), "x".into());
        })),
        ("bad header name", Box::new(|t| {
            t.fixed_headers.insert("X Bad".into(), "x".into());
        })),
        ("header value control", Box::new(|t| {
            t.fixed_headers.insert("X-A".into(), "a\r\nb".into());
        })),
        ("agent header forbidden", Box::new(|t| t.agent_headers.push("Cookie".into()))),
        ("notes too long", Box::new(|t| t.notes = "x".repeat(32 * 1024 + 1))),
        ("test method", Box::new(|t| t.test.as_mut().unwrap().method = "POST".into())),
        ("test path", Box::new(|t| t.test.as_mut().unwrap().path = "api".into())),
        ("test expect", Box::new(|t| t.test.as_mut().unwrap().expect = "2xx".into())),
        ("timeout", Box::new(|t| t.limits.timeout_secs = 121)),
        ("concurrent", Box::new(|t| t.limits.concurrent = 9)),
        ("rate", Box::new(|t| t.limits.per_second = 0)),
        ("bad var", Box::new(|t| t.vars.push("Region".into()))),
        ("read_posts", Box::new(|t| t.read_posts.push("search".into()))),
        (
            "same field twice",
            Box::new(|t| {
                t.auth = Auth::Basic { username: "k".into(), password: "k".into(), username_is_secret: true };
            }),
        ),
        (
            "auth header forbidden",
            Box::new(|t| {
                t.auth = Auth::Header { header: "Authorization2 x".into(), prefix: None, value: "value".into() };
            }),
        ),
        (
            "four extra headers",
            Box::new(|t| {
                t.extra_secret_headers = (0..4).map(|i| ExtraSecretHeader { header: format!("X-K{i}"), field: format!("k{i}") }).collect();
            }),
        ),
    ];
    for (what, f) in cases {
        let mut t = loremapi();
        f(&mut t);
        assert!(t.validate().is_err(), "{what} was accepted");
    }
}

#[test]
fn auth_schemes_and_fields() {
    let mut t = loremapi();
    t.auth = Auth::Basic { username: "user".into(), password: "pass".into(), username_is_secret: false };
    assert_eq!(t.secret_fields(), vec!["pass"]);
    assert_eq!(t.plain_fields(), vec!["user"]);
    t.auth = Auth::Header { header: "X-Api-Key".into(), prefix: Some("Key ".into()), value: "api_key".into() };
    t.extra_secret_headers = vec![ExtraSecretHeader { header: "X-Org-Key".into(), field: "org_key".into() }];
    t.validate().unwrap();
    assert_eq!(t.secret_fields(), vec!["api_key", "org_key"]);
    t.auth = Auth::Query { param: "key".into(), value: "value".into() };
    t.extra_secret_headers.clear();
    assert_eq!(t.secret_fields(), vec!["value"]);
    t.auth = Auth::None;
    assert!(t.secret_fields().is_empty());
    t.validate().unwrap();
}

#[test]
fn instances_and_limits() {
    let mut c = Connections::default();
    c.add_template(loremapi()).unwrap();
    assert!(c.add_template(loremapi()).is_err(), "duplicate template");
    let r = Reference::parse("loremapi/catalog/stage").unwrap();
    c.upsert_instance(Instance::new(&r)).unwrap();
    assert!(c.instance(&r).is_some());
    // Environment the template does not list.
    assert!(c.upsert_instance(Instance::new(&Reference::parse("loremapi/catalog/dev").unwrap())).is_err());
    // A template with projects needs one; without, none.
    assert!(c.upsert_instance(Instance::new(&Reference::parse("loremapi/stage").unwrap())).is_err());
    // Unknown template.
    assert!(c.upsert_instance(Instance::new(&Reference::parse("other/stage").unwrap())).is_err());
    assert_eq!(c.instances_of("loremapi").count(), 1);
    c.remove_instance(&r);
    assert!(c.instance(&r).is_none());

    // 2 000 instances per template.
    let mut t = loremapi();
    t.name = "big".into();
    t.environments = vec![Environment::new("e")];
    c.add_template(t).unwrap();
    for i in 0..2000 {
        c.upsert_instance(Instance::new(&Reference::parse(&format!("big/p{i}/e")).unwrap())).unwrap();
    }
    assert!(c.upsert_instance(Instance::new(&Reference::parse("big/p2000/e").unwrap())).is_err());
    // Replacing an existing one is not a new one.
    c.upsert_instance(Instance::new(&Reference::parse("big/p5/e").unwrap())).unwrap();
}

#[test]
fn effective_base_url_placeholders() {
    let mut t = loremapi();
    t.base_url = "https://{env}.orders.example/{project}/api".into();
    t.vars = vec!["region".into()];
    t.validate().unwrap();
    let mut i = Instance::new(&Reference::parse("loremapi/catalog/stage").unwrap());
    assert_eq!(t.effective_base_url(&i).unwrap(), "https://stage.orders.example/catalog/api");
    i.base_url = Some("https://{region}.x.example".into());
    i.vars.insert("region".into(), "eu".into());
    assert_eq!(t.effective_base_url(&i).unwrap(), "https://eu.x.example");
    i.vars.insert("region".into(), "EU/../x".into());
    assert!(t.effective_base_url(&i).is_err());
    i.vars.clear();
    assert!(t.effective_base_url(&i).is_err(), "missing variable");
    // The environment's override is used before the template's.
    let mut t2 = loremapi();
    t2.environments[2].base_url = Some("https://prod.example".into());
    let i2 = Instance::new(&Reference::parse("loremapi/catalog/prod").unwrap());
    assert_eq!(t2.effective_base_url(&i2).unwrap(), "https://prod.example");
}

#[test]
fn connections_round_trip_keeps_unknown_members() {
    let mut c = Connections::default();
    c.add_template(loremapi()).unwrap();
    let mut i = Instance::new(&Reference::parse("loremapi/catalog/stage").unwrap());
    i.label = Some("Catalog".into());
    c.upsert_instance(i).unwrap();
    let mut v = serde_json::to_value(&c).unwrap();
    v["something_new"] = serde_json::json!(1);
    v["instances"][0]["also_new"] = serde_json::json!("x");
    let c2: Connections = serde_json::from_value(v).unwrap();
    let v2 = serde_json::to_value(&c2).unwrap();
    assert_eq!(v2["something_new"], 1);
    assert_eq!(v2["instances"][0]["also_new"], "x");
    c2.validate().unwrap();
}

#[test]
fn folders_grants() {
    let mut f = Folders::default();
    f.set_on("/home/u/p", "loremapi", true);
    assert!(f.is_on("/home/u/p", "loremapi"));
    assert!(!f.is_on("/home/u/q", "loremapi"));
    f.set_on("/home/u/p", "loremapi", false);
    assert!(!f.is_on("/home/u/p", "loremapi"));
    let v: Folders = serde_json::from_str(r#"{"k": {"on": ["loremapi"], "reads": {"loremapi/*/stage": "allow"}}}"#).unwrap();
    assert!(v.is_on("k", "loremapi"));
    assert_eq!(v.read_grant("k", &Reference::parse("loremapi/catalog/stage").unwrap()), Some(Reads::Allow));
    assert_eq!(v.read_grant("k", &Reference::parse("loremapi/catalog/tst").unwrap()), None);
}

/// The item counts of `connections.json` and `folders.json` are
/// bounded on load. A file over a count is refused whole with a message naming the file and
/// the limit (never a partial load); at the limit it loads. Saving over a count is refused too.
#[test]
fn files_over_an_item_count_are_refused_whole() {
    use ferrum_vault::keystore::MemoryKeyStore;
    use ferrum_vault::store::VaultDir;
    let d = tempfile::tempdir().unwrap();
    let dir = VaultDir::open(d.path(), &MemoryKeyStore::new()).unwrap();
    let write = |name: &str, v: &serde_json::Value| std::fs::write(dir.root().join(name), serde_json::to_vec(v).unwrap()).unwrap();
    let base = serde_json::to_value(loremapi()).unwrap();
    let file = |t: serde_json::Value, instances: Vec<serde_json::Value>| serde_json::json!({"templates": [t], "instances": instances});
    // (what is set, at the limit, one over, the limit's words)
    type Edit = Box<dyn Fn(&mut serde_json::Value, usize)>;
    let cases: Vec<(&str, usize, Edit, bool)> = vec![
        ("variables", MAX_VARS, Box::new(|t, n| t["vars"] = serde_json::json!((0..n).map(|i| format!("v{i}")).collect::<Vec<_>>())), false),
        ("read POST paths", MAX_READ_POSTS, Box::new(|t, n| t["read_posts"] = serde_json::json!((0..n).map(|i| format!("/r{i}")).collect::<Vec<_>>())), false),
        ("fixed headers", MAX_FIXED_HEADERS, Box::new(|t, n| t["fixed_headers"] = serde_json::Value::Object((0..n).map(|i| (format!("x-f{i}"), serde_json::json!("v"))).collect())), false),
        ("agent headers", MAX_AGENT_HEADERS, Box::new(|t, n| t["agent_headers"] = serde_json::json!((0..n).map(|i| format!("x-a{i}")).collect::<Vec<_>>())), false),
        ("environments", MAX_ENVIRONMENTS, Box::new(|t, n| t["environments"] = serde_json::json!((0..n).map(|i| serde_json::json!({"name": format!("e{i}"), "protected": false, "reads": "ask"})).collect::<Vec<_>>())), false),
        ("variables of one instance", MAX_INSTANCE_FIELDS, Box::new(|i, n| i["vars"] = serde_json::Value::Object((0..n).map(|k| (format!("v{k}"), serde_json::json!("a"))).collect())), true),
        ("plain fields of one instance", MAX_INSTANCE_FIELDS, Box::new(|i, n| i["plain"] = serde_json::Value::Object((0..n).map(|k| (format!("p{k}"), serde_json::json!("a"))).collect())), true),
    ];
    for (what, limit, edit, on_instance) in &cases {
        for (n, ok) in [(*limit, true), (*limit + 1, false)] {
            let mut t = base.clone();
            let mut i = serde_json::json!({"template": "loremapi", "project": "catalog", "environment": "stage"});
            if *on_instance { edit(&mut i, n) } else { edit(&mut t, n) }
            write("connections.json", &file(t, vec![i]));
            match dir.load_connections() {
                Err(e) if !ok => {
                    let m = e.to_string();
                    assert!(m.contains("connections.json") && m.contains(&format!("at most {limit} {what}")), "{what}: {m}");
                }
                // at the limit the counts pass (the file may still fail another rule, never a count)
                Err(e) if ok => assert!(!e.to_string().contains("at most"), "{what} at the limit: {e}"),
                Ok(c) if !ok => panic!("{what}: {} templates loaded over the limit", c.templates.len()),
                _ => {}
            }
        }
    }
    // templates and instances
    let many_t: Vec<serde_json::Value> = (0..=MAX_TEMPLATES).map(|k| { let mut t = base.clone(); t["name"] = serde_json::json!(format!("t{k}")); t }).collect();
    write("connections.json", &serde_json::json!({"templates": many_t, "instances": []}));
    let m = dir.load_connections().unwrap_err().to_string();
    assert!(m.contains("connections.json") && m.contains(&format!("at most {MAX_TEMPLATES} templates")), "{m}");
    let many_i: Vec<serde_json::Value> = (0..=MAX_INSTANCES).map(|k| serde_json::json!({"template": "loremapi", "project": format!("p{k}"), "environment": "stage"})).collect();
    write("connections.json", &file(base.clone(), many_i));
    let m = dir.load_connections().unwrap_err().to_string();
    assert!(m.contains("connections.json") && m.contains(&format!("at most {MAX_INSTANCES} instances")), "{m}");
    let per: Vec<serde_json::Value> = (0..=MAX_INSTANCES_PER_TEMPLATE).map(|k| serde_json::json!({"template": "loremapi", "project": format!("p{k}"), "environment": "stage"})).collect();
    write("connections.json", &file(base.clone(), per));
    let m = dir.load_connections().unwrap_err().to_string();
    assert!(m.contains("connections.json") && m.contains(&format!("at most {MAX_INSTANCES_PER_TEMPLATE} instances of one template")), "{m}");
    // folders.json: entries, switches and grants of one entry
    let folders = |entries: usize, on: usize, reads: usize| {
        let mut m = serde_json::Map::new();
        for k in 0..entries {
            let mut e = serde_json::json!({"on": [], "reads": {}});
            if k == 0 {
                e["on"] = serde_json::json!((0..on).map(|i| format!("t{i}")).collect::<Vec<_>>());
                e["reads"] = serde_json::Value::Object((0..reads).map(|i| (format!("t{i}/*/stage"), serde_json::json!("allow"))).collect());
            }
            m.insert(format!("/f/{k}"), e);
        }
        serde_json::Value::Object(m)
    };
    for (e, on, reads, limit, what) in [
        (MAX_FOLDER_ENTRIES, 1, 1, MAX_FOLDER_ENTRIES, "folders"),
        (1, MAX_FOLDER_LOAD_ITEMS, 0, MAX_FOLDER_LOAD_ITEMS, "switches in one folder"),
        (1, 0, MAX_FOLDER_LOAD_ITEMS, MAX_FOLDER_LOAD_ITEMS, "read grants in one folder"),
    ] {
        write("folders.json", &folders(e, on, reads));
        let f = dir.load_folders().unwrap_or_else(|x| panic!("{what} at the limit: {x}"));
        assert_eq!(f.0.len(), e);
        let over = |x: usize| if x == limit { x + 1 } else { x };
        write("folders.json", &folders(over(e), if what.starts_with("switches") { over(on) } else { on }, if what.starts_with("read") { over(reads) } else { reads }));
        let m = dir.load_folders().unwrap_err().to_string();
        assert!(m.contains("folders.json") && m.contains(&format!("at most {limit} {what}")), "{what}: {m}");
    }
    // a save over a count is refused too (the next load would refuse the file)
    let mut big = Folders::default();
    for k in 0..=MAX_FOLDER_ENTRIES {
        big.set_on(&format!("/g/{k}"), "loremapi", true);
    }
    assert!(dir.save_folders(&big).unwrap_err().to_string().contains(&format!("at most {MAX_FOLDER_ENTRIES} folders")));
}

/// A key sent as the Basic user name with an empty password (`curl -u <key>:`, as Stripe,
/// Mailgun and Twilio document it): the template's password field name is empty, so no
/// password is stored and the user name is the one secret field. Only a SECRET user name may
/// have it: a plain user name with an empty password would be a connection with no key at all.
#[test]
fn a_basic_key_as_the_user_name_has_an_empty_password_field() {
    let lone = Auth::Basic { username: "username".into(), password: String::new(), username_is_secret: true };
    let t = quick_template("stripe", "https://api.example.test", lone.clone(), true).expect("the user name as the one key");
    assert_eq!(t.secret_fields(), ["username"]);
    assert!(t.plain_fields().is_empty(), "never a plain value");
    assert_eq!(t.auth_fields(), ["username"], "no empty name listed");
    // the file form: the empty name is written and read back as it is (no new member)
    let j = serde_json::to_value(&t).unwrap();
    assert_eq!(j["auth"], serde_json::json!({"scheme": "basic", "username": "username", "password": "", "username_is_secret": true}));
    let back: Template = serde_json::from_value(j).unwrap();
    assert_eq!(back.auth, lone);
    back.validate().unwrap();
    // a plain user name with an empty password: refused, as a template and as a quick key
    let plain = Auth::Basic { username: "username".into(), password: String::new(), username_is_secret: false };
    let e = quick_template("stripe", "https://api.example.test", plain.clone(), true).unwrap_err();
    assert_eq!(e, BASIC_NEEDS_A_SECRET);
    let mut t2 = t.clone();
    t2.auth = plain;
    assert_eq!(t2.validate().unwrap_err().0, BASIC_NEEDS_A_SECRET);
    // an older file's Basic template (no password member) still reads as before
    let old: Template = serde_json::from_value(serde_json::json!({
        "name": "old", "base_url": "https://api.example.test", "environments": [{"name": "default"}],
        "auth": {"scheme": "basic"}
    }))
    .unwrap();
    assert_eq!(old.secret_fields(), ["username", "password"]);
    old.validate().unwrap();
}

/// A key saved from an agent's proposal
/// carries the mark `proposed` (the agent's kind, the date, whether a request was sent). A
/// template without it writes no member at all, so a file of an older build reads and writes
/// as before.
#[test]
fn the_proposed_mark_round_trips_and_is_left_out_when_absent() {
    let t = loremapi();
    assert_eq!(t.proposed, None, "an older file has no mark");
    let j = serde_json::to_value(&t).unwrap();
    assert!(j.get("proposed").is_none(), "no member written when there is no mark");
    assert!(!t.extra.contains_key("proposed"));
    let mut m = t.clone();
    m.proposed = Some(Proposed { agent: Proposer::ClaudeCode, on: "2026-12-07".into(), used: false });
    let j = serde_json::to_value(&m).unwrap();
    assert_eq!(j["proposed"], serde_json::json!({"agent": "claude-code", "on": "2026-12-07", "used": false}));
    let back: Template = serde_json::from_value(j).unwrap();
    assert_eq!(back, m);
    assert!(!back.extra.contains_key("proposed"), "the mark is a typed member, not an unknown one");
    // `used` absent reads as false; Codex is written as `codex`
    let mut j = serde_json::to_value(&t).unwrap();
    j["proposed"] = serde_json::json!({"agent": "codex", "on": "2026-12-07"});
    let back: Template = serde_json::from_value(j).unwrap();
    assert_eq!(back.proposed, Some(Proposed { agent: Proposer::Codex, on: "2026-12-07".into(), used: false }));
    // the member sits between `notes` and `openapi` in the written file
    let text = serde_json::to_string(&m).unwrap();
    let at = |k: &str| text.find(&format!("\"{k}\":")).unwrap();
    assert!(at("notes") < at("proposed") && at("proposed") < at("openapi"), "{text}");
}

#[test]
fn an_unknown_proposer_is_kept_as_other_and_has_no_label() {
    let p: Proposed = serde_json::from_value(serde_json::json!({"agent": "some-new-agent", "on": "2026-12-07", "used": true})).unwrap();
    assert_eq!(p.agent, Proposer::Other);
    assert_eq!(p.agent.label(), None);
    assert!(p.used);
    assert_eq!(Proposer::ClaudeCode.label(), Some("Claude Code"));
    assert_eq!(Proposer::Codex.label(), Some("Codex"));
}

#[test]
fn a_mark_with_a_bad_date_has_no_date() {
    let mark = |on: &str| Proposed { agent: Proposer::ClaudeCode, on: on.into(), used: false };
    assert_eq!(mark("2026-12-07").date(), Some("2026-12-07"));
    for bad in ["", "2026-12-7", "2026-12-07 ", " 2026-12-07", "2026/12/07", "2026-1a-07", "yesterday", "2026-12-07T10:00:00Z", "２０２６-12-07", "20261207xx"] {
        assert_eq!(mark(bad).date(), None, "{bad:?}");
    }
}

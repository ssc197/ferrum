//! The effort picker: the `effort` config option built from the current model's own
//! `supportedEffortLevels` (the `initialize` answer), set live with `apply_flag_settings`.

use super::*;

const EFFORT_MODELS: &str = r#"[
 {"value":"default","displayName":"Default (recommended)","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},
 {"value":"sonnet46","displayName":"Sonnet 4.6","supportsEffort":true,"supportedEffortLevels":["low","medium","high"]},
 {"value":"haiku","displayName":"Haiku"}]"#;

fn cfg_effort(model: Option<&str>) -> ClaudeConfig {
    let f = CliFeatures { ask_mode_value: "manual".into(), detected: true, ..Default::default() };
    let mut c = ClaudeConfig::new("/opt/bin/claude".into(), f, 42);
    c.model = model.map(str::to_string);
    c
}

/// [`ready_with`] with the models the CLI lists given as JSON text.
fn ready_models(models: &str, cfg: ClaudeConfig) -> (T, Vec<ClaudeOut>) {
    let mut b = ClaudeBridge::new(cfg);
    b.on_client(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    let out = b.on_client(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/w","mcpServers":[]}}));
    let (child, spec) = spawns(&out).pop().unwrap();
    let a = args(&spec);
    let sid = a[a.iter().position(|x| x == SID_ARG).unwrap() + 1].clone();
    let rid = lines(&out).pop().unwrap().1["request_id"].as_str().unwrap().to_string();
    let models: Value = serde_json::from_str(models).unwrap();
    let resp = json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{"models": models, "commands":[]}}});
    let out = b.on_child_line(child, &resp.to_string());
    (T { b, sid, child, next: 10 }, out)
}

fn effort_of(options: &Value) -> Option<Value> {
    options.as_array()?.iter().find(|o| o["id"] == "effort").cloned()
}

fn values_of(o: &Value) -> Vec<String> {
    o["options"].as_array().unwrap().iter().map(|v| v["value"].as_str().unwrap().to_string()).collect()
}

fn ok(rid: &Value) -> Value {
    json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{}}})
}

fn set_effort(t: &mut T, v: &str) -> (i64, Vec<ClaudeOut>) {
    let sid = t.sid.clone();
    t.req("session/set_config_option", json!({"sessionId":sid,"configId":"effort","value":v}))
}

#[test]
fn offered_from_the_current_models_levels() {
    let (_t, out) = ready_models(EFFORT_MODELS, cfg_effort(None));
    let o = effort_of(&response(&out, 2)["result"]["configOptions"]).expect("an effort option");
    assert_eq!(o["name"], "Effort");
    assert_eq!(o["type"], "select");
    assert_eq!(o["currentValue"], "default");
    assert_eq!(values_of(&o), ["default", "low", "medium", "high", "xhigh", "max"]);
    assert_eq!(o["options"][0]["name"], "Default");
    // the model option stays first
    assert_eq!(response(&out, 2)["result"]["configOptions"][0]["id"], "model");
}

#[test]
fn absent_for_a_model_without_levels() {
    let (_t, out) = ready_models(EFFORT_MODELS, cfg_effort(Some("haiku")));
    assert_eq!(effort_of(&response(&out, 2)["result"]["configOptions"]), None);
    assert_eq!(response(&out, 2)["result"]["configOptions"].as_array().unwrap().len(), 1);
}

#[test]
fn absent_when_the_fields_are_missing_or_say_no() {
    let (_t, out) = ready_models(MODELS, cfg_effort(None));
    assert_eq!(response(&out, 2)["result"]["configOptions"].as_array().unwrap().len(), 1, "an older CLI: nothing is painted");
    let off = r#"[{"value":"default","displayName":"Default","supportsEffort":false,"supportedEffortLevels":["low"]}]"#;
    let (_t, out) = ready_models(off, cfg_effort(None));
    assert_eq!(effort_of(&response(&out, 2)["result"]["configOptions"]), None);
    let empty = r#"[{"value":"default","displayName":"Default","supportsEffort":true,"supportedEffortLevels":[]}]"#;
    let (_t, out) = ready_models(empty, cfg_effort(None));
    assert_eq!(effort_of(&response(&out, 2)["result"]["configOptions"]), None);
}

#[test]
fn a_pick_sends_apply_flag_settings_and_answers_with_the_new_options() {
    let (mut t, _) = ready_models(EFFORT_MODELS, cfg_effort(None));
    let (id, out) = set_effort(&mut t, "high");
    let l = lines(&out);
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].1["type"], "control_request");
    assert_eq!(l[0].1["request"], json!({"subtype":"apply_flag_settings","settings":{"effortLevel":"high"}}));
    assert!(values(&out).is_empty(), "answered when the CLI answers");
    let out = t.cli(ok(&l[0].1["request_id"]));
    let o = effort_of(&response(&out, id)["result"]["configOptions"]).unwrap();
    assert_eq!(o["currentValue"], "high");
}

#[test]
fn default_sends_null_not_a_string() {
    let (mut t, _) = ready_models(EFFORT_MODELS, cfg_effort(None));
    let (_, out) = set_effort(&mut t, "high");
    t.cli(ok(&lines(&out)[0].1["request_id"]));
    let (id, out) = set_effort(&mut t, "default");
    let l = lines(&out);
    assert_eq!(l[0].1["request"], json!({"subtype":"apply_flag_settings","settings":{"effortLevel":null}}));
    let out = t.cli(ok(&l[0].1["request_id"]));
    assert_eq!(effort_of(&response(&out, id)["result"]["configOptions"]).unwrap()["currentValue"], "default");
}

#[test]
fn a_level_the_model_does_not_list_is_refused_without_sending() {
    let (mut t, _) = ready_models(EFFORT_MODELS, cfg_effort(Some("sonnet46")));
    let (id, out) = set_effort(&mut t, "max");
    assert_eq!(response(&out, id)["error"]["code"], code::INVALID_PARAMS);
    assert!(lines(&out).is_empty());
    let (id, out) = set_effort(&mut t, "--bogus");
    assert_eq!(response(&out, id)["error"]["code"], code::INVALID_PARAMS);
}

#[test]
fn an_error_answer_keeps_the_old_value() {
    let (mut t, _) = ready_models(EFFORT_MODELS, cfg_effort(None));
    let (_, out) = set_effort(&mut t, "low");
    t.cli(ok(&lines(&out)[0].1["request_id"]));
    let (id, out) = set_effort(&mut t, "high");
    let rid = lines(&out)[0].1["request_id"].clone();
    let out = t.cli(json!({"type":"control_response","response":{"subtype":"error","request_id":rid,"error":"not now"}}));
    let e = &response(&out, id)["error"];
    assert!(e["message"].as_str().unwrap().contains("not now"), "{e}");
    // the next options still show the old value
    let (id, out) = set_effort(&mut t, "low");
    let out2 = t.cli(ok(&lines(&out)[0].1["request_id"]));
    assert_eq!(effort_of(&response(&out2, id)["result"]["configOptions"]).unwrap()["currentValue"], "low");
}

#[test]
fn a_model_change_falls_back_to_default_when_the_level_is_unsupported() {
    let (mut t, _) = ready_models(EFFORT_MODELS, cfg_effort(None));
    let (_, out) = set_effort(&mut t, "max");
    t.cli(ok(&lines(&out)[0].1["request_id"]));
    let sid = t.sid.clone();
    let (id, out) = t.req("session/set_config_option", json!({"sessionId":sid,"configId":"model","value":"sonnet46"}));
    let rid = lines(&out)[0].1["request_id"].clone();
    let out = t.cli(ok(&rid));
    let l = lines(&out);
    assert_eq!(l.len(), 1, "{out:?}");
    assert_eq!(l[0].1["request"], json!({"subtype":"apply_flag_settings","settings":{"effortLevel":null}}));
    let o = effort_of(&response(&out, id)["result"]["configOptions"]).unwrap();
    assert_eq!(o["currentValue"], "default");
    assert_eq!(values_of(&o), ["default", "low", "medium", "high"]);
    t.cli(ok(&l[0].1["request_id"]));
    // a supported level stays and sends nothing
    let (_, out) = set_effort(&mut t, "medium");
    t.cli(ok(&lines(&out)[0].1["request_id"]));
    let (id, out) = t.req("session/set_config_option", json!({"sessionId":sid,"configId":"model","value":"default"}));
    let out = t.cli(ok(&lines(&out)[0].1["request_id"]));
    assert!(lines(&out).is_empty());
    assert_eq!(effort_of(&response(&out, id)["result"]["configOptions"]).unwrap()["currentValue"], "medium");
}

#[test]
fn a_model_without_levels_drops_the_option_and_resets() {
    let (mut t, _) = ready_models(EFFORT_MODELS, cfg_effort(None));
    let (_, out) = set_effort(&mut t, "high");
    t.cli(ok(&lines(&out)[0].1["request_id"]));
    let sid = t.sid.clone();
    let (id, out) = t.req("session/set_config_option", json!({"sessionId":sid,"configId":"model","value":"haiku"}));
    let out = t.cli(ok(&lines(&out)[0].1["request_id"]));
    assert_eq!(lines(&out)[0].1["request"]["settings"], json!({"effortLevel":null}));
    assert_eq!(effort_of(&response(&out, id)["result"]["configOptions"]), None);
}

#[test]
fn a_pick_while_down_is_applied_by_control_request_and_no_effort_argument_is_ever_passed() {
    let (mut t, _) = ready_models(EFFORT_MODELS, cfg_effort(None));
    t.b.on_child_exit(t.child, Some(0));
    let (id, out) = set_effort(&mut t, "xhigh");
    assert!(lines(&out).is_empty());
    assert_eq!(effort_of(&response(&out, id)["result"]["configOptions"]).unwrap()["currentValue"], "xhigh");
    let (child, spec, out) = exit_and_prompt_after(&mut t);
    assert!(!args(&spec).iter().any(|a| a.starts_with("--effort")), "{:?}", args(&spec));
    let init = lines(&out).pop().unwrap().1;
    t.child = child;
    let models: Value = serde_json::from_str(EFFORT_MODELS).unwrap();
    let out = t.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":init["request_id"],"response":{"models":models}}}));
    let l = lines(&out);
    assert_eq!(l[0].1["request"], json!({"subtype":"apply_flag_settings","settings":{"effortLevel":"xhigh"}}), "{out:?}");
    assert_eq!(l[1].1["type"], "user", "the queued prompt follows");
}

/// The prompt after a pick made while down (the process is already gone).
fn exit_and_prompt_after(t: &mut T) -> (ChildId, LaunchSpec, Vec<ClaudeOut>) {
    let (_, out) = t.prompt("again");
    let (child, spec) = spawns(&out).pop().unwrap();
    (child, spec, out)
}

#[test]
fn a_remembered_level_the_restarted_model_lacks_is_dropped() {
    let (mut t, _) = ready_models(EFFORT_MODELS, cfg_effort(None));
    t.b.on_child_exit(t.child, Some(0));
    set_effort(&mut t, "max");
    let (child, _, out) = exit_and_prompt_after(&mut t);
    let init = lines(&out).pop().unwrap().1;
    t.child = child;
    // the restarted CLI lists levels without `max` for the model
    let models = json!([{"value":"default","displayName":"Default","supportsEffort":true,"supportedEffortLevels":["low","high"]}]);
    let out = t.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":init["request_id"],"response":{"models":models}}}));
    assert!(lines(&out).iter().all(|(_, l)| l["type"] == "user"), "nothing unsupported is sent: {out:?}");
}

/// A pick made while the process is still starting is applied right after `initialize`.
#[test]
fn a_pick_during_starting_is_applied_after_initialize() {
    let (mut t, _) = ready_models(EFFORT_MODELS, cfg_effort(None));
    t.b.on_child_exit(t.child, Some(0));
    let (_, out) = t.prompt("again");
    let (child, _) = spawns(&out).pop().unwrap();
    let init = lines(&out).pop().unwrap().1;
    t.child = child;
    let (id, out) = set_effort(&mut t, "medium");
    assert!(lines(&out).is_empty(), "the process is not ready: nothing is sent yet");
    assert_eq!(effort_of(&response(&out, id)["result"]["configOptions"]).unwrap()["currentValue"], "medium");
    let models: Value = serde_json::from_str(EFFORT_MODELS).unwrap();
    let out = t.cli(json!({"type":"control_response","response":{"subtype":"success","request_id":init["request_id"],"response":{"models":models}}}));
    let l = lines(&out);
    assert_eq!(l[0].1["request"], json!({"subtype":"apply_flag_settings","settings":{"effortLevel":"medium"}}));
    assert_eq!(l[1].1["type"], "user");
}

/// The process exits with a pick pending: the client gets an answer.
#[test]
fn an_exit_with_a_pending_pick_answers_the_client() {
    let (mut t, _) = ready_models(EFFORT_MODELS, cfg_effort(None));
    let (id, _) = set_effort(&mut t, "high");
    let out = t.b.on_child_exit(t.child, Some(1));
    assert_eq!(response(&out, id)["error"]["code"], code::AGENT_EXITED);
}

/// The model answer comes first, then the effort answer for a level the new model lacks:
/// the bridge sends Default (null) and shows Default.
#[test]
fn a_late_effort_answer_after_a_model_change_falls_back() {
    let (mut t, _) = ready_models(EFFORT_MODELS, cfg_effort(None));
    let sid = t.sid.clone();
    let (_, mo) = t.req("session/set_config_option", json!({"sessionId":sid,"configId":"model","value":"sonnet46"}));
    let model_rid = lines(&mo)[0].1["request_id"].clone();
    let (id, eo) = set_effort(&mut t, "max");
    let effort_rid = lines(&eo)[0].1["request_id"].clone();
    t.cli(ok(&model_rid));
    let out = t.cli(ok(&effort_rid));
    let l = lines(&out);
    assert_eq!(l.len(), 1, "{out:?}");
    assert_eq!(l[0].1["request"], json!({"subtype":"apply_flag_settings","settings":{"effortLevel":null}}));
    let o = effort_of(&response(&out, id)["result"]["configOptions"]).unwrap();
    assert_eq!(o["currentValue"], "default");
}

/// A pick the client cancelled: a later error answer changes nothing and shows no notice; a
/// later success answer shows what the CLI now has.
#[test]
fn a_cancelled_pick_answered_later_leaves_the_chip_true() {
    let (mut t, _) = ready_models(EFFORT_MODELS, cfg_effort(None));
    let (_, out) = set_effort(&mut t, "low");
    t.cli(ok(&lines(&out)[0].1["request_id"]));
    // cancelled, then refused: still low, no notice
    let (id, out) = set_effort(&mut t, "high");
    let rid = lines(&out)[0].1["request_id"].clone();
    let out = t.client(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId": id}}));
    assert_eq!(response(&out, id)["error"]["code"], code::REQUEST_CANCELLED);
    let out = t.cli(json!({"type":"control_response","response":{"subtype":"error","request_id":rid,"error":"no"}}));
    assert!(updates(&out).is_empty(), "no notice, no reset: {out:?}");
    let (id, out) = set_effort(&mut t, "low");
    let out = t.cli(ok(&lines(&out)[0].1["request_id"]));
    assert_eq!(effort_of(&response(&out, id)["result"]["configOptions"]).unwrap()["currentValue"], "low");
    // cancelled, then accepted: the CLI has high, the chip says so
    let (id, out) = set_effort(&mut t, "high");
    let rid = lines(&out)[0].1["request_id"].clone();
    t.client(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId": id}}));
    let out = t.cli(ok(&rid));
    let up = updates(&out);
    assert_eq!(effort_of(&up[0]["configOptions"]).unwrap()["currentValue"], "high");
}

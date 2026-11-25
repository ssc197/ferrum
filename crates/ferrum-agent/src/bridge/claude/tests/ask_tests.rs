//! `AskUserQuestion`: asked of the client, answered only by the user's own selections.

use super::*;

fn ask_input() -> Value {
    json!({"questions":[
        {"question":"Which library?","header":"Library","multiSelect":false,"options":[{"label":"A","description":"first"},{"label":"B","description":"second"}]},
        {"question":"Which checks?","header":"Checks","multiSelect":true,"options":[{"label":"lint","description":"l"},{"label":"test","description":"t"}]}
    ]})
}

fn ask_use(rid: &str, tool: &str, input: Value, interaction: bool) -> Value {
    json!({"type":"control_request","request_id":rid,"request":{"subtype":"can_use_tool","tool_name":tool,"input":input,"tool_use_id":"toolu_q","requires_user_interaction":interaction}})
}

fn ask_request(out: &[ClaudeOut]) -> Value {
    values(out).into_iter().find(|v| v["method"] == ask::METHOD).unwrap_or_else(|| panic!("no question request in {out:?}"))
}

fn answered(list: Value) -> Value {
    json!({"outcome":{"outcome":"answered","answers":list}})
}

fn ask_started() -> (T, Value) {
    let mut t = ready();
    t.prompt("ask me");
    let out = t.cli(ask_use("q1", "AskUserQuestion", ask_input(), true));
    let r = ask_request(&out);
    (t, r)
}

#[test]
fn ask_user_question_is_asked_of_the_client() {
    let (_t, r) = ask_started();
    assert_eq!(r["params"]["toolCall"]["toolCallId"], "toolu_q");
    assert_eq!(r["params"]["questions"][1]["multiSelect"], true);
    assert_eq!(r["params"]["questions"][0]["options"][1], json!({"label":"B","description":"second"}));
}

#[test]
fn ask_user_question_answer_is_the_documented_shape() {
    let (mut t, r) = ask_started();
    let l = answer(&mut t, &r, answered(json!([{"selected":["B"]},{"selected":["test","lint"],"other":"docs"}])));
    assert_eq!(l.len(), 1);
    let resp = &l[0].1["response"]["response"];
    assert_eq!(resp["behavior"], "allow");
    assert_eq!(resp["toolUseID"], "toolu_q");
    let upd = &resp["updatedInput"];
    assert_eq!(upd["questions"], ask_input()["questions"], "the questions travel back unchanged");
    assert_eq!(upd["answers"], json!({"Which library?":"B","Which checks?":"lint, test, docs"}));
}

#[test]
fn ask_user_question_never_allows_without_the_users_selections() {
    for bad in [
        json!({"outcome":{"outcome":"declined"}}),
        json!({"outcome":{"outcome":"cancelled"}}),
        selected("allow"),
        json!({"outcome":{"outcome":"answered","answers":[{"selected":["A"]}]}}),
        json!({"outcome":{"outcome":"answered","answers":[{"selected":["Z"]},{"selected":["lint"]}]}}),
        json!({"outcome":{"outcome":"answered","answers":[{"selected":["A","B"]},{"selected":["lint"]}]}}),
        json!({"outcome":{"outcome":"answered","answers":[{"selected":[]},{"selected":["lint"]}]}}),
        json!(null),
    ] {
        let (mut t, r) = ask_started();
        let l = answer(&mut t, &r, bad.clone());
        assert_eq!(l.len(), 1, "{bad}");
        assert_eq!(l[0].1["response"]["response"]["behavior"], "deny", "{bad}");
        assert!(l[0].1["response"]["response"].get("updatedInput").is_none(), "{bad}");
    }
}

#[test]
fn ask_user_question_stop_and_withdraw_are_denials() {
    // Stop: denied with interrupt, the late answer reaches nobody
    let (mut t, r) = ask_started();
    let sid = t.sid.clone();
    let out = t.client(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":sid}}));
    let l = lines(&out);
    assert_eq!(l[0].1["response"]["response"]["behavior"], "deny");
    assert_eq!(l[0].1["response"]["response"]["interrupt"], true);
    assert!(answer(&mut t, &r, answered(json!([{"selected":["A"]},{"selected":["lint"]}]))).is_empty());
    // withdrawn by the CLI
    let (mut t, r) = ask_started();
    let out = t.cli(json!({"type":"control_cancel_request","request_id":"q1"}));
    assert_eq!(values(&out)[0]["method"], "$/cancel_request");
    assert!(answer(&mut t, &r, answered(json!([{"selected":["A"]},{"selected":["lint"]}]))).is_empty());
}

#[test]
fn unsupported_interactions_are_declined_with_the_new_wording() {
    let want = |tool: &str| format!("Claude Code asked for input Ferrum cannot show yet ('{tool}'). It was told you declined; reply in the chat instead.");
    for (tool, input) in [("SomethingNew", json!({"x":1})), ("AskUserQuestion", json!({"questions":"not a list"})), ("AskUserQuestion", json!({"questions":[{"question":"q","options":[]}]}))] {
        let mut t = ready();
        t.prompt("x");
        let out = t.cli(ask_use("q1", tool, input, true));
        let l = lines(&out);
        assert_eq!(l[0].1["response"]["response"]["behavior"], "deny");
        let notes: Vec<String> = updates(&out).iter().filter(|u| u["sessionUpdate"] == "notice").map(|u| u["title"].as_str().unwrap().to_string()).collect();
        assert_eq!(notes, [want(tool)]);
        assert!(!l[0].1["response"]["response"]["message"].as_str().unwrap().contains("terminal"));
    }
    // over the size caps: the existing refuse rule, with its reason
    let mut t = ready();
    t.prompt("x");
    let big = json!({"questions":[{"question":"q","options":[{"label":"x".repeat(70_000)}]}]});
    let out = t.cli(ask_use("q1", "AskUserQuestion", big, true));
    assert_eq!(lines(&out)[0].1["response"]["response"]["behavior"], "deny");
    assert!(values(&out).iter().all(|v| v["method"] != ask::METHOD));
    let many = json!({"questions": (0..5).map(|i| json!({"question":format!("q{i}"),"options":[{"label":"x"}]})).collect::<Vec<_>>()});
    let out = t.cli(ask_use("q2", "AskUserQuestion", many, true));
    assert_eq!(lines(&out)[0].1["response"]["response"]["behavior"], "deny");
    assert!(values(&out).iter().all(|v| v["method"] != ask::METHOD));
}

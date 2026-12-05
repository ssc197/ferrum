//! The request card of a Vault `fetch`: the
//! card the runtime parks for a call that needs the user ([`card_of`]), and the one place that
//! sends the user's decision to the vault service ([`on_connection_answered`]).
//!
//! * **Only the user's click decides.** `Command::HubDecide` is built here and nowhere else
//!   in the app, from `RuntimeEvent::ConnectionAnswered` alone: the runtime emits it only from
//!   `answer_connection`, which `agent::answer` calls for the card the user answered (the
//!   chat view's input guard and deliberate focus move in front of it). The call it names is
//!   the one the app stored when it parked that card, never anything the agent sent. No MCP
//!   message, notification, keybinding or command argument reaches this.
//! * **Everything from the agent is shown revealed.** Every string of the card's facts passes
//!   `reveal_text` (single-line fields also have their line breaks and tabs made visible);
//!   body lines are cut at [`LINE_CHARS`] characters with a fact saying what was not shown.
//! * **No answer after the agent gave up.** An allow on a call older than Claude Code's
//!   `TOOL_TIMEOUT_MS` (counted from when the runtime received it, before any time Pause held
//!   it, compared at the click: no timer) sends nothing: the call is answered `cancelled` and dropped in the service.

use crate::workbench::Workbench;
use ferrum_agent::bridge::claude::hub::TOOL_TIMEOUT_MS;
use ferrum_agent::policy::{reveal, reveal_text};
use ferrum_agent::runtime::{Choice, ConnectionCard, McpReqId, PromptId};
use ferrum_vault::service::{CardDecision, CardFacts, Command};
use std::time::Duration;

/// Characters of one body line on the card; the rest is counted in a fact.
pub const LINE_CHARS: usize = 600;

/// Characters of the agent's reason on the card; the rest is counted in a fact.
pub const REASON_CHARS: usize = 300;

/// What an ended card says after a stale approval.
pub const STOPPED_WAITING: &str = "The agent stopped waiting";

/// `s` revealed on one line: `reveal_text`, then its line breaks and tabs made visible too.
fn one_line(s: &str) -> String {
    reveal_text(s).chars().map(|c| if c == '\n' || c == '\t' { reveal(c.encode_utf8(&mut [0; 4])) } else { c.to_string() }).collect()
}

/// The agent's reason on one line (revealed, its line breaks and tabs made visible: it never
/// draws a line of its own), cut at [`REASON_CHARS`]; and the characters cut.
fn reason_of(r: &str) -> (String, usize) {
    let shown = one_line(r);
    let n = shown.chars().count();
    if n <= REASON_CHARS {
        return (shown, 0);
    }
    (shown.chars().take(REASON_CHARS).collect(), n - REASON_CHARS)
}

/// `n` with a space between thousands ("48 211").
fn thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

/// The body's lines, each revealed and cut at [`LINE_CHARS`], and the fact about the cut ones.
fn body_lines(body: &str) -> (Vec<String>, Option<String>) {
    let (mut long, mut hidden) = (0usize, 0usize);
    let lines = body
        .split('\n')
        .map(|l| {
            let shown = reveal_text(l);
            let n = shown.chars().count();
            if n <= LINE_CHARS {
                return shown;
            }
            long += 1;
            hidden += n - LINE_CHARS;
            shown.chars().take(LINE_CHARS).collect()
        })
        .collect();
    let fact = (long > 0).then(|| {
        let lines = if long == 1 { "1 line".to_string() } else { format!("{} lines", thousands(long)) };
        let chars = if hidden == 1 { "1 character".to_string() } else { format!("{} characters", thousands(hidden)) };
        format!("{lines} longer than {} characters, {chars} not shown", thousands(LINE_CHARS))
    });
    (lines, fact)
}

/// The card of `facts`. Every agent-sourced string (the reason, the URL's
/// path and query, header names and values, body lines) through `reveal_text`, and every other
/// fact the service gave too; body lines cut at 600 characters with a fact ("3 lines longer
/// than 600 characters, 48 211 characters not shown"); facts, the dangerous one first:
/// "Deletes", "Protected environment: <env>", the auth fact, "<n> bytes", "Treated as a read by
/// this template's rule". `typed_env` is Some(env) only for a protected write; the reads grant
/// only when the service offers it, its label saying it covers every project of the template's
/// environment in this folder. The agent's reason is one labelled quote on one line, cut at
/// [`REASON_CHARS`] with a fact; a body that is not text is counted and said not shown.
pub fn card_of(facts: &CardFacts, agent_name: &str, rpc_id: &str) -> ConnectionCard {
    let env = one_line(&facts.environment);
    let (body, cut) = match &facts.body {
        Some(b) => body_lines(b),
        None => (Vec::new(), None),
    };
    let mut shown = Vec::new();
    if facts.deletes {
        shown.push("Deletes".to_string());
    }
    if facts.protected {
        shown.push(format!("Protected environment: {env}"));
    }
    shown.push(one_line(&facts.auth_fact));
    if facts.body_bytes > 0 || facts.body.is_some() {
        shown.push(if facts.body_bytes == 1 { "1 byte".to_string() } else { format!("{} bytes", thousands(facts.body_bytes)) });
    }
    // bytes the service could not show as text (not UTF-8): counted above, never shown
    if facts.body.is_none() && facts.body_bytes > 0 {
        shown.push("The body is not text: its content is not shown".to_string());
    }
    if facts.treated_as_read {
        shown.push("Treated as a read by this template's rule".to_string());
    }
    shown.extend(cut);
    let reason = facts.reason.as_deref().map(|r| {
        let (quote, hidden) = reason_of(r);
        if hidden > 0 {
            let chars = if hidden == 1 { "1 character".to_string() } else { format!("{} characters", thousands(hidden)) };
            shown.push(format!("The reason is longer than {REASON_CHARS} characters, {chars} not shown"));
        }
        format!("{} says: \u{201c}{quote}\u{201d}", one_line(agent_name))
    });
    let template = one_line(&facts.template);
    // the grant's pattern is `<template>/*/<env>` for a template with projects
    let projects = facts.reference.split('/').count() == 3;
    let reads_grant_label = facts.offer_reads_grant.then(|| {
        if projects {
            format!("Always Allow Reads of {template} {env} in This Folder (Every Project)")
        } else {
            format!("Always Allow Reads of {template} {env} in This Folder")
        }
    });
    let write = facts.write || facts.deletes;
    ConnectionCard {
        reference: one_line(&facts.reference),
        method: one_line(&facts.method),
        url: one_line(&facts.url),
        headers: facts.agent_headers.iter().map(|(k, v)| (one_line(k), one_line(v))).collect(),
        body,
        body_sha256: one_line(&facts.body_sha256),
        body_bytes: facts.body_bytes as u64,
        typed_env: (facts.protected && write).then(|| env.clone()),
        protected: facts.protected,
        write,
        deletes: facts.deletes,
        facts: shown,
        reason,
        reads_grant_label,
        rpc_id: one_line(rpc_id),
        limit: false,
    }
}

/// The decision a card's choice stands for (`None`: none may be sent for it).
fn decision_of(choice: &Choice, card: &ConnectionCard) -> Option<CardDecision> {
    match choice {
        Choice::Deny => Some(CardDecision::Deny),
        Choice::AllowOnce => Some(CardDecision::AllowOnce),
        // only on a card that offered it (the runtime offers it only then too)
        Choice::AllowReadsInFolder if card.reads_grant_label.is_some() && !card.write && !card.protected => Some(CardDecision::AllowReadsInFolder),
        _ => None,
    }
}

/// Was the call `arrived` (the workbench clock at its `McpRequest`) given up by the agent at
/// `now`? Claude Code waits `TOOL_TIMEOUT_MS` for a tool call; an older one is not answered.
pub fn stale(arrived: Duration, now: Duration) -> bool {
    now.saturating_sub(arrived) > Duration::from_millis(TOOL_TIMEOUT_MS)
}

/// The user answered connection card `prompt` of connection `conn` (the runtime's
/// `ConnectionAnswered`, emitted only by `answer_connection` for the card the user answered):
/// the one place the app sends `HubDecide`. It names the service call the app stored when it
/// parked THIS card (the runtime's call `req` with `prompt` as its live card), never anything
/// from the agent. A Deny is sent as the user's decision and the agent is told at once with a
/// fixed sentence; an allow on a call the agent gave up on (older than `TOOL_TIMEOUT_MS`), or
/// that the hub may no longer serve, sends nothing and drops the call in the service.
pub fn on_connection_answered(wb: &mut Workbench, conn: &str, prompt: PromptId, req: McpReqId, choice: &Choice, card: &ConnectionCard) {
    use super::hub;
    let Some(call) = hub::card_call(wb, conn, req, prompt) else {
        // not a card the app parked or still holds: nothing is sent (the runtime ends a call
        // it still holds with its turn, answered `cancelled`)
        return;
    };
    let decision = decision_of(choice, card);
    let Some(decision) = decision.filter(|d| *d == CardDecision::Deny || hub::still_served(wb, conn, &call.session)) else {
        hub::drop_card_call(wb, conn, req, &call, None);
        return;
    };
    if decision == CardDecision::Deny {
        hub::denied_by_user(wb, conn, req, &call);
        // the user's decision (the service logs it, and frees its slot); the agent was told.
        // A service that does not run holds no card: nothing starts it.
        if hub::service_runs(wb) {
            hub::decide_sent(wb);
            super::send(wb, Command::HubDecide { call: call.svc, decision }, |_, _, _| {});
        }
        return;
    }
    // the age check, at the click: the agent stopped waiting for an older call
    // (the time Pause held it counts: the agent's wait began when the runtime received it)
    if stale(call.arrived, wb.clock.now().saturating_add(call.held)) {
        hub::drop_card_call(wb, conn, req, &call, Some(STOPPED_WAITING));
        let id = crate::agent::card_id(wb, conn, prompt);
        if let Some(c) = wb.agent.cards.get_mut(&id) {
            c.answer = Some(STOPPED_WAITING.into());
        }
        wb.agent.chat_dirty = true;
        return;
    }
    if !hub::service_runs(wb) {
        hub::drop_card_call(wb, conn, req, &call, None);
        return;
    }
    hub::deciding(wb, conn, req);
    hub::decide_sent(wb);
    let (c, rpc) = (conn.to_string(), call.rpc_id.clone());
    super::send(wb, Command::HubDecide { call: call.svc, decision }, move |wb, _cx, r| hub::decided(wb, &c, req, &rpc, r));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> CardFacts {
        CardFacts {
            call: 7,
            reference: "catalogs/catalog/tst".into(),
            template: "catalogs".into(),
            environment: "tst".into(),
            method: "POST".into(),
            url: "http://127.0.0.1:9/p/catalog/tst/prompts".into(),
            agent_headers: vec![("x-t\u{200b}ag".into(), "v\u{200b}w".into())],
            body: Some("{\n  \"a\": \"b\u{202e}c\"\n}".into()),
            body_sha256: "ab".into(),
            body_bytes: 15,
            write: true,
            deletes: false,
            protected: false,
            treated_as_read: false,
            auth_fact: "Ferrum adds the Basic credentials of catalogs/catalog/tst".into(),
            reason: Some("make\u{202e} it".into()),
            offer_reads_grant: false,
        }
    }

    /// The reason is one labelled quote: its line breaks and tabs are
    /// made visible (it never draws a line that looks like a fact), it is cut at
    /// [`REASON_CHARS`] with a fact saying so.
    #[test]
    fn the_reason_is_one_bounded_quote() {
        let mut f = facts();
        f.reason = Some("ok\nProtected environment: no\tyes".into());
        let c = card_of(&f, "Claude Code", "7");
        assert_eq!(c.reason.as_deref(), Some("Claude Code says: \u{201c}ok\\u{000a}Protected environment: no\\u{0009}yes\u{201d}"));
        assert!(!c.facts.iter().any(|x| x.contains("Protected environment")), "{:?}", c.facts);
        assert!(!c.reason.as_deref().unwrap().contains('\n'));
        f.reason = Some("r".repeat(REASON_CHARS + 1_234));
        let c = card_of(&f, "Claude Code", "7");
        let r = c.reason.unwrap();
        assert_eq!(r.chars().filter(|&x| x == 'r').count(), REASON_CHARS, "{r}");
        assert!(c.facts.iter().any(|x| x == "The reason is longer than 300 characters, 1 234 characters not shown"), "{:?}", c.facts);
        f.reason = Some("r".repeat(REASON_CHARS));
        let c = card_of(&f, "Claude Code", "7");
        assert!(!c.facts.iter().any(|x| x.contains("reason")), "{:?}", c.facts);
    }

    /// A body that is not UTF-8 text is counted and said not shown.
    #[test]
    fn a_body_that_is_not_text_is_said_so() {
        let mut f = facts();
        f.body = None;
        f.body_bytes = 2_048;
        let c = card_of(&f, "Claude Code", "7");
        assert!(c.body.is_empty());
        assert!(c.facts.iter().any(|x| x == "2 048 bytes"), "{:?}", c.facts);
        assert!(c.facts.iter().any(|x| x == "The body is not text: its content is not shown"), "{:?}", c.facts);
        f.body_bytes = 0;
        assert!(!card_of(&f, "Claude Code", "7").facts.iter().any(|x| x.contains("not text")), "no body: no fact");
        assert!(!card_of(&facts(), "Claude Code", "7").facts.iter().any(|x| x.contains("not text")), "a text body: no fact");
    }

    #[test]
    fn every_agent_string_is_revealed() {
        let mut f = facts();
        f.url = "http://h/p\u{202e}x?q=a\u{200b}b".into();
        let c = card_of(&f, "Claude Code", "7");
        let all = format!("{c:?}");
        for hidden in ['\u{202e}', '\u{200b}'] {
            assert!(!all.contains(hidden), "{all}");
        }
        assert_eq!(c.headers, vec![("x-t\\u{200b}ag".to_string(), "v\\u{200b}w".to_string())]);
        assert_eq!(c.body[1], "  \"a\": \"b\\u{202e}c\"");
        assert_eq!(c.url, "http://h/p\\u{202e}x?q=a\\u{200b}b");
        assert_eq!(c.reason.as_deref(), Some("Claude Code says: \u{201c}make\\u{202e} it\u{201d}")); // the reason is quoted (Minor 4)
        // one-line fields keep no line break
        f.reference = "a\nb".into();
        assert_eq!(card_of(&f, "x", "1").reference, "a\\u{000a}b");
    }

    #[test]
    fn long_lines_are_cut_with_a_fact() {
        let mut f = facts();
        let long = "x".repeat(2_000);
        f.body = Some(format!("short\n{long}\n{long}\n{}", "y".repeat(46_011)));
        let c = card_of(&f, "Claude Code", "7");
        assert!(c.body.iter().all(|l| l.chars().count() <= LINE_CHARS));
        assert!(c.facts.contains(&"3 lines longer than 600 characters, 48 211 characters not shown".to_string()), "{:?}", c.facts);
        f.body = Some(long);
        let c = card_of(&f, "Claude Code", "7");
        assert!(c.facts.contains(&"1 line longer than 600 characters, 1 400 characters not shown".to_string()), "{:?}", c.facts);
    }

    #[test]
    fn facts_in_order_and_the_typed_name_only_for_a_protected_write() {
        let mut f = facts();
        f.protected = true;
        f.environment = "prod".into();
        f.deletes = true;
        let c = card_of(&f, "Claude Code", "7");
        assert_eq!(c.facts[0], "Deletes");
        assert_eq!(c.facts[1], "Protected environment: prod");
        assert_eq!(c.facts[2], f.auth_fact);
        assert_eq!(c.facts[3], "15 bytes");
        assert_eq!(c.typed_env.as_deref(), Some("prod"));
        f.write = false;
        f.deletes = false;
        assert_eq!(card_of(&f, "Claude Code", "7").typed_env, None, "a protected read types nothing");
        f.protected = false;
        f.write = true;
        assert_eq!(card_of(&f, "Claude Code", "7").typed_env, None, "an unprotected write types nothing");
    }

    #[test]
    fn the_reads_grant_only_when_offered_and_says_every_project() {
        let mut f = facts();
        f.write = false;
        f.method = "GET".into();
        f.body = None;
        f.body_bytes = 0;
        assert_eq!(card_of(&f, "Claude Code", "7").reads_grant_label, None);
        f.offer_reads_grant = true;
        assert_eq!(card_of(&f, "Claude Code", "7").reads_grant_label.as_deref(), Some("Always Allow Reads of catalogs tst in This Folder (Every Project)"));
        f.reference = "plain/tst".into();
        f.template = "plain".into();
        assert_eq!(card_of(&f, "Claude Code", "7").reads_grant_label.as_deref(), Some("Always Allow Reads of plain tst in This Folder"));
        assert!(!card_of(&f, "Claude Code", "7").facts.iter().any(|x| x.ends_with("bytes")), "no body, no size");
    }

    #[test]
    fn the_grant_is_never_sent_for_a_card_that_did_not_offer_it() {
        let mut f = facts();
        let c = card_of(&f, "Claude Code", "7");
        assert_eq!(decision_of(&Choice::AllowReadsInFolder, &c), None);
        f.write = false;
        f.offer_reads_grant = true;
        let c = card_of(&f, "Claude Code", "7");
        assert_eq!(decision_of(&Choice::AllowReadsInFolder, &c), Some(CardDecision::AllowReadsInFolder));
        assert_eq!(decision_of(&Choice::AllowSession, &c), None);
        assert_eq!(decision_of(&Choice::Deny, &c), Some(CardDecision::Deny));
    }

    #[test]
    fn stale_is_strictly_older_than_the_timeout() {
        let t = Duration::from_millis(TOOL_TIMEOUT_MS);
        assert!(!stale(Duration::ZERO, t));
        assert!(stale(Duration::ZERO, t + Duration::from_millis(1)));
        assert!(!stale(Duration::from_secs(5), Duration::ZERO), "a clock that went back is not old");
    }

    #[test]
    fn thousands_are_spaced() {
        assert_eq!(thousands(48_211), "48 211");
        assert_eq!(thousands(600), "600");
        assert_eq!(thousands(1_000_000), "1 000 000");
    }

    /// `HubDecide` is built in this file only, in
    /// [`on_connection_answered`], which only the runtime's `ConnectionAnswered` arm calls; the
    /// runtime emits that event only from `answer_connection`.
    #[test]
    fn only_the_answered_card_sends_a_decision() {
        let decide = concat!("Hub", "Decide");
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        let mut dirs = vec![src.clone()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    files.push(p);
                }
            }
        }
        assert!(files.len() > 50, "the crate's sources were found");
        let code = |t: &str| -> Vec<String> { t.lines().map(str::trim).filter(|l| !l.starts_with("//")).map(str::to_string).collect() };
        for f in &files {
            let text = std::fs::read_to_string(f).unwrap();
            let rel = f.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
            let lines = code(&text);
            let uses: Vec<&String> = lines.iter().filter(|l| l.contains(decide) || l.contains(concat!("Card", "Decision"))).collect();
            if rel == "vault/cards.rs" {
                // the two sends of on_connection_answered, and nothing in the tests below
                let body = code(text.split("#[cfg(test)]").next().unwrap()).join("\n");
                let send = concat!("Command::", "Hub", "Decide");
                assert_eq!(body.matches(send).count(), 2, "the Deny and the allow of on_connection_answered");
                let start = body.find("pub fn on_connection_answered").unwrap();
                assert!(body.find(send).unwrap() > start, "both sends are in on_connection_answered");
                assert!(!body[start + 1..].contains("\npub fn "), "on_connection_answered is the last function");
            } else {
                assert!(uses.is_empty(), "{rel} names the card decision: only vault/cards.rs may ({uses:?})");
            }
            let calls = lines.iter().filter(|l| l.contains("on_connection_answered(")).count();
            match rel.as_str() {
                "agent/mod.rs" => {
                    assert_eq!(calls, 1, "one caller");
                    let l = lines.iter().find(|l| l.contains("on_connection_answered(")).unwrap();
                    assert!(l.starts_with("RuntimeEvent::ConnectionAnswered"), "called from the runtime's event only: {l}");
                }
                "vault/cards.rs" => {}
                _ => assert_eq!(calls, 0, "{rel} calls on_connection_answered"),
            }
        }
        // the runtime emits the event only where the user's answer is checked
        let rt = include_str!("../../../ferrum-agent/src/runtime/connection.rs");
        assert_eq!(rt.matches("RuntimeEvent::ConnectionAnswered {").count(), 1);
        let at = rt.find("RuntimeEvent::ConnectionAnswered {").unwrap();
        let f = rt[..at].rfind("pub fn ").unwrap();
        assert!(rt[f..].starts_with("pub fn answer_connection("), "emitted by answer_connection only");
        let runtime = include_str!("../../../ferrum-agent/src/runtime.rs");
        assert_eq!(runtime.matches("RuntimeEvent::ConnectionAnswered {").count(), 0, "runtime.rs never emits it");
    }

    /// The commands that answer a card for a test are test-only (a window
    /// that is not a scripted test never registers them, so no keybinding reaches them).
    #[test]
    fn the_card_answering_test_commands_are_test_only() {
        let src = include_str!("../agent/mod.rs");
        for id in ["agent.test.answer", "agent.test.typeConfirm", "agent.test.skewClock"] {
            let at = src.find(&format!("Command::new(\"{id}\"")).unwrap_or_else(|| panic!("{id} is registered"));
            let rest = &src[at..];
            let end = rest.find("c.register(").unwrap_or(rest.len());
            assert!(rest[..end].contains(".test_only()"), "{id} is test-only");
        }
    }
}

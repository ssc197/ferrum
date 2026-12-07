//! Codex's own threads, as its app server lists and reads them (codex-cli 0.145.0 schema,
//! `ThreadListResponse` / `ThreadReadResponse`): `thread/list {cwd, limit, sortKey}` and
//! `thread/read {threadId, includeTurns: true}`. The Codex bridge asks (`_ferrum/history`,
//! no model call, no tokens) and these functions turn the answers into [`Listing`] /
//! [`Transcript`].

use serde_json::{Value, json};

use super::{CODEX, Item, LIST_MAX, Listing, Summary, TEXT_MAX, TITLE_MAX, Transcript, cap, one_line, valid_id};

/// The `thread/list` parameters for `folder`.
pub fn list_params(folder: &str) -> Value {
    json!({ "cwd": folder, "limit": LIST_MAX, "sortKey": "updated_at", "archived": false })
}

/// The `thread/read` parameters.
pub fn read_params(id: &str) -> Value {
    json!({ "threadId": id, "includeTurns": true })
}

fn secs_ms(v: Option<&Value>) -> i64 {
    v.and_then(Value::as_i64).map_or(0, |s| s.saturating_mul(1000))
}

/// A `thread/list` answer: the threads of exactly `folder` (others are dropped), titled by
/// their name, else their preview (the first user message).
pub fn listing(result: &Value, folder: &str) -> Listing {
    let mut out = Listing::default();
    let Some(data) = result.get("data").and_then(Value::as_array) else {
        out.notes.push("Codex answered the chat list in a form Ferrum does not know.".into());
        return out;
    };
    for t in data.iter().take(LIST_MAX) {
        let Some(id) = t.get("id").and_then(Value::as_str).filter(|i| valid_id(i)) else { continue };
        // exactly this folder: a thread that reports none is not one of its chats
        if t.get("cwd").and_then(Value::as_str) != Some(folder) || t.get("ephemeral").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let name = t.get("name").and_then(Value::as_str).map(|s| one_line(s, TITLE_MAX)).filter(|s| !s.is_empty());
        let preview = t.get("preview").and_then(Value::as_str).map(|s| one_line(s, TITLE_MAX)).filter(|s| !s.is_empty());
        let Some(title) = name.or(preview) else { continue };
        out.items.push(Summary { agent: CODEX.into(), agent_name: None, id: id.to_string(), title, created_ms: secs_ms(t.get("createdAt")), updated_ms: secs_ms(t.get("updatedAt")), messages: None });
    }
    if result.get("nextCursor").and_then(Value::as_str).is_some() {
        out.notes.push(format!("Codex: only the newest {LIST_MAX} chats are listed."));
    }
    out
}

fn status_of(item: &Value) -> String {
    match item.get("status").and_then(Value::as_str) {
        Some("failed" | "declined") => "failed".into(),
        _ => "completed".into(),
    }
}

/// A `thread/read` answer (with turns): user and agent messages, reasoning summaries, tool
/// calls with their output.
pub fn transcript(result: &Value) -> Transcript {
    let mut t = Transcript::default();
    let th = result.get("thread").unwrap_or(&Value::Null);
    t.title = th.get("name").and_then(Value::as_str).map(|s| one_line(s, TITLE_MAX)).filter(|s| !s.is_empty());
    let turns = th.get("turns").and_then(Value::as_array).cloned().unwrap_or_default();
    for turn in &turns {
        for it in turn.get("items").and_then(Value::as_array).into_iter().flatten() {
            let s = |k: &str| it.get(k).and_then(Value::as_str).unwrap_or("");
            let id = cap(s("id"), 200);
            match s("type") {
                "userMessage" => {
                    let text: Vec<&str> = it.get("content").and_then(Value::as_array).into_iter().flatten().filter(|c| c.get("type").and_then(Value::as_str) == Some("text")).filter_map(|c| c.get("text").and_then(Value::as_str)).collect();
                    if !text.is_empty() {
                        t.items.push(Item::User(cap(&text.join("\n"), TEXT_MAX)));
                    }
                }
                "agentMessage" if !s("text").trim().is_empty() => t.items.push(Item::Agent(cap(s("text"), TEXT_MAX))),
                "reasoning" => {
                    let parts: Vec<&str> = it.get("summary").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
                    if !parts.is_empty() {
                        t.items.push(Item::Thought(cap(&parts.join("\n\n"), TEXT_MAX)));
                    }
                }
                "commandExecution" => {
                    let cmd = match it.get("command") {
                        Some(Value::String(c)) => c.clone(),
                        Some(Value::Array(a)) => crate::bridge::codex::quote_argv(&a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect::<Vec<_>>()),
                        _ => String::new(),
                    };
                    let out = it.get("aggregatedOutput").and_then(Value::as_str).unwrap_or("");
                    let tail = if out.len() > TEXT_MAX { &out[out.floor_char_boundary(out.len() - TEXT_MAX)..] } else { out };
                    t.items.push(Item::Tool { id, title: one_line(&format!("Run {cmd}"), 300), name: String::new(), kind: "execute".into(), status: status_of(it), output: tail.to_string() });
                }
                "fileChange" => {
                    let paths: Vec<&str> = it.get("changes").and_then(Value::as_array).into_iter().flatten().filter_map(|c| c.get("path").and_then(Value::as_str)).take(8).collect();
                    t.items.push(Item::Tool { id, title: one_line(&format!("Edit {}", paths.join(", ")), 300), name: String::new(), kind: "edit".into(), status: status_of(it), output: String::new() });
                }
                // (the name as Claude Code spells an MCP tool: a server named `ferrum` is a claim)
                "mcpToolCall" => t.items.push(Item::Tool { id, title: one_line(&format!("{}: {}", s("server"), s("tool")), 300), name: cap(&format!("mcp__{}__{}", s("server"), s("tool")), 200), kind: "other".into(), status: status_of(it), output: String::new() }),
                "webSearch" => t.items.push(Item::Tool { id, title: one_line(&format!("Search {}", s("query")), 300), name: String::new(), kind: "fetch".into(), status: "completed".into(), output: String::new() }),
                _ => {}
            }
        }
    }
    t.bound();
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_keeps_this_folder_only() {
        let r = json!({"data": [
            {"id": "t1", "cwd": "/w", "name": null, "preview": "hello there", "createdAt": 10, "updatedAt": 20, "ephemeral": false},
            {"id": "t2", "cwd": "/other", "preview": "no", "createdAt": 1, "updatedAt": 2},
            {"id": "t3", "cwd": "/w", "name": "Named", "preview": "x", "createdAt": 1, "updatedAt": 2},
            {"id": "../bad", "cwd": "/w", "preview": "x"},
            {"id": "t4", "cwd": "/w", "preview": ""}
        ], "nextCursor": null});
        let l = listing(&r, "/w");
        assert_eq!(l.items.iter().map(|s| (s.id.as_str(), s.title.as_str())).collect::<Vec<_>>(), vec![("t1", "hello there"), ("t3", "Named")]);
        assert_eq!(l.items[0].updated_ms, 20_000);
    }

    #[test]
    fn read_items() {
        let r = json!({"thread": {"name": "N", "turns": [{"items": [
            {"type": "userMessage", "id": "u", "content": [{"type": "text", "text": "do it"}]},
            {"type": "reasoning", "id": "r", "summary": ["thinking"], "content": []},
            {"type": "commandExecution", "id": "c", "command": "ls", "aggregatedOutput": "a\n", "status": "completed"},
            {"type": "fileChange", "id": "f", "changes": [{"path": "/w/a.txt"}], "status": "declined"},
            {"type": "agentMessage", "id": "m", "text": "done"}
        ]}]}});
        let t = transcript(&r);
        assert_eq!(t.title.as_deref(), Some("N"));
        assert_eq!(t.items.len(), 5);
        assert_eq!(t.items[0], Item::User("do it".into()));
        assert!(matches!(&t.items[3], Item::Tool { status, kind, .. } if status == "failed" && kind == "edit"));
        assert_eq!(t.items[4], Item::Agent("done".into()));
    }

    /// An MCP call keeps the tool's name as Claude Code spells
    /// it, so a restored call of a server named `ferrum` is painted as the agent's claim.
    #[test]
    fn an_mcp_call_keeps_its_tool_name() {
        let r = json!({"thread": {"turns": [{"items": [{"type": "mcpToolCall", "id": "m", "server": "ferrum", "tool": "fetch", "status": "completed"}]}]}});
        let t = transcript(&r);
        assert!(matches!(&t.items[0], Item::Tool { name, .. } if name == "mcp__ferrum__fetch"), "{:?}", t.items);
    }
}

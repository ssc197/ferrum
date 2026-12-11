//! Ferrum's editor tools for agents: the `ferrum_editor` MCP server.
//!
//! One tool, `open_file`: show a file in Ferrum for the user (a tab in the editor, or the side
//! pane in Agent Mode). It only shows: it never writes, creates or deletes anything. The server
//! is separate from the Vault's `ferrum` server and is attached on its own condition (the app's
//! `ferrum.agent.openFileTool` setting), so the Vault's gates never decide it and it never
//! decides theirs.
//!
//! Everything here is pure: the server's description for the bridge's own handshake answers,
//! the strict check of a call's arguments, the tool answers and the titles of the chat's row.
//! Everything from the agent is hostile: a refusal names the member, never echoes its value.

use serde_json::{Map, Value, json};

use crate::bridge::claude::hub::HubServer;

/// The server's name. Reserved like `ferrum` ([`crate::customize::is_reserved_mcp_name`]).
pub const SERVER_NAME: &str = "ferrum_editor";
/// The tool's name on the server.
pub const OPEN_FILE: &str = "open_file";
/// The tool as Claude Code names it.
pub const CLAUDE_OPEN_FILE: &str = "mcp__ferrum_editor__open_file";
/// Calls of one prompt turn that may open a file; every later one of the turn is refused.
pub const MAX_OPENS_PER_TURN: u32 = 5;
/// The longest path accepted, in characters.
pub const MAX_PATH_CHARS: usize = 4096;
/// The largest line number accepted.
pub const MAX_LINE: u32 = 10_000_000;
/// MCP protocol versions the server speaks, preferred first.
pub const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// The server's instructions (`initialize`).
pub const INSTRUCTIONS: &str = "These tools show things to the user in Ferrum, the editor they are using. \
When the user asks to see or open a file in Ferrum, call `open_file` with its path. It only \
shows the file: it never changes, creates or deletes anything.";

/// The tool's description.
pub const DESCRIPTION: &str = "Open a file in Ferrum so the user can see it: a tab in the editor, or the side pane in Agent Mode. \
Use it when the user asks to see or open a file in Ferrum. A path relative to the project folder is \
taken from that folder. Files outside the project folder open read-only. It never changes the file. \
At most 5 files per turn.";

// The refusals: fixed sentences, nothing of a call in them.
pub const BAD_PATH: &str = "path: must be an absolute path or one relative to the project folder, without .. parts";
pub const NOT_FOUND: &str = "the file does not exist";
pub const IS_DIRECTORY: &str = "the path is a folder, not a file";
pub const NOT_A_FILE: &str = "the path is not a regular file";
pub const TOO_LARGE: &str = "the file is larger than Ferrum opens for an agent (16 MB)";
pub const PRIVATE: &str = "Ferrum does not show files of its own data folder or of a credential store";
pub const TOO_MANY: &str = "at most 5 files can be opened in one turn";
pub const TURNED_OFF: &str = "opening files is turned off in Ferrum's settings";
pub const NOT_AVAILABLE: &str = "Ferrum cannot open files for this chat";
pub const NOT_OPENED: &str = "Ferrum could not open the file";

/// The `tools/list` result: `{"tools": [open_file]}`.
pub fn tools_list() -> Value {
    json!({"tools": [
        {"name": OPEN_FILE,
         "description": DESCRIPTION,
         "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
         "inputSchema": {"type": "object", "additionalProperties": false, "required": ["path"], "properties": {
            "path": {"type": "string", "minLength": 1, "maxLength": MAX_PATH_CHARS, "description": "The file: absolute, or relative to the project folder"},
            "line": {"type": "integer", "minimum": 1, "maximum": MAX_LINE, "description": "A line to scroll to (1 is the first)"}}}},
    ]})
}

/// The server the bridge answers the handshake for.
pub fn server() -> HubServer {
    HubServer {
        name: SERVER_NAME.to_string(),
        tools: tools_list(),
        instructions: INSTRUCTIONS.to_string(),
        versions: PROTOCOL_VERSIONS.iter().map(|v| v.to_string()).collect(),
        server_version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// A checked `open_file` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenArgs {
    pub path: String,
    pub line: Option<u32>,
}

/// The call's JSON-RPC id when it is one that can be answered (a string of at most 256 bytes
/// or an integer).
pub fn call_id(message: &Value) -> Value {
    match message.get("id") {
        Some(Value::String(s)) if s.len() <= 256 => json!(s),
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => Value::Number(n.clone()),
        _ => Value::Null,
    }
}

/// The arguments of a `tools/call` message for `open_file`, checked exactly: `path` a string
/// of 1 to [`MAX_PATH_CHARS`] characters without a control character, `line` an integer of 1
/// to [`MAX_LINE`], nothing else. The error names the member and the rule only.
pub fn parse_call(message: &Value) -> Result<OpenArgs, String> {
    if message.get("method").and_then(Value::as_str) != Some("tools/call") {
        return Err("only tools/call is answered".into());
    }
    let Some(params) = message.get("params").and_then(Value::as_object) else { return Err("params: must be an object".into()) };
    if params.get("name").and_then(Value::as_str) != Some(OPEN_FILE) {
        return Err("name: not a tool of this server".into());
    }
    let empty = Map::new();
    let args = match params.get("arguments") {
        None => &empty,
        Some(Value::Object(a)) => a,
        Some(_) => return Err("arguments: must be an object".into()),
    };
    if args.keys().any(|k| k != "path" && k != "line") {
        return Err("arguments: only path and line are allowed".into());
    }
    let path = match args.get("path") {
        None => return Err("path: required".into()),
        Some(Value::String(s)) => s,
        Some(_) => return Err("path: must be a string".into()),
    };
    let n = path.chars().take(MAX_PATH_CHARS + 1).count();
    if n == 0 || n > MAX_PATH_CHARS {
        return Err(format!("path: must be 1 to {MAX_PATH_CHARS} characters"));
    }
    if path.chars().any(char::is_control) {
        return Err("path: must not hold control characters".into());
    }
    let line = match args.get("line") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_u64() {
            Some(l) if (1..=u64::from(MAX_LINE)).contains(&l) => Some(l as u32),
            _ => return Err(format!("line: must be an integer of 1 to {MAX_LINE}")),
        },
    };
    Ok(OpenArgs { path: path.clone(), line })
}

/// A successful tool answer: one text item holding the compact JSON of `body`.
pub fn tool_result(id: &Value, body: &Value) -> Value {
    let text = serde_json::to_string(body).unwrap_or_else(|_| "null".into());
    json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": text}]}})
}

/// A refused call: `isError` with `{"error": {"code", "message"}}`.
pub fn tool_error(id: &Value, code: &str, message: &str) -> Value {
    let text = serde_json::to_string(&json!({"error": {"code": code, "message": message}})).unwrap_or_else(|_| "null".into());
    json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": text}], "isError": true}})
}

/// The last part of a path as the agent wrote it (either separator), every hidden character
/// made visible, at most 80 characters.
pub fn file_name(path: &str) -> String {
    let name = path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("");
    let name = if name.is_empty() { path } else { name };
    let cut: String = name.chars().take(80).collect();
    let mut shown = crate::policy::reveal(&cut);
    if name.chars().nth(80).is_some() {
        shown.push('\u{2026}');
    }
    shown
}

/// The row of an `open_file` call: `Open <file name>` (display only, from the unchecked input).
pub fn row_title(input: &Value) -> String {
    match input.get("path").and_then(Value::as_str) {
        Some(p) if !p.is_empty() => format!("Open {}", file_name(p)),
        _ => "Open a file".to_string(),
    }
}

/// The row of its result: `Opened <file name>`, or `Could not open <file name>`.
pub fn row_done(input: &Value, is_error: bool) -> String {
    let name = match input.get("path").and_then(Value::as_str) {
        Some(p) if !p.is_empty() => file_name(p),
        _ => "a file".to_string(),
    };
    if is_error { format!("Could not open {name}") } else { format!("Opened {name}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(args: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "open_file", "arguments": args}})
    }

    #[test]
    fn the_tool_is_listed_read_only_with_a_strict_schema() {
        let t = &tools_list()["tools"];
        assert_eq!(t.as_array().map(Vec::len), Some(1));
        assert_eq!(t[0]["name"], "open_file");
        assert_eq!(t[0]["annotations"]["readOnlyHint"], true);
        assert_eq!(t[0]["inputSchema"]["additionalProperties"], false);
        assert_eq!(t[0]["inputSchema"]["required"], json!(["path"]));
        assert!(t[0]["description"].as_str().unwrap().contains("asks to see or open a file in Ferrum"));
        let s = server();
        assert_eq!(s.name, SERVER_NAME);
        assert_eq!(s.tools, tools_list());
        assert_eq!(CLAUDE_OPEN_FILE, format!("mcp__{SERVER_NAME}__{OPEN_FILE}"));
    }

    #[test]
    fn arguments_are_checked_exactly() {
        assert_eq!(parse_call(&call(json!({"path": "a/b.json"}))), Ok(OpenArgs { path: "a/b.json".into(), line: None }));
        assert_eq!(parse_call(&call(json!({"path": "/x", "line": 12}))), Ok(OpenArgs { path: "/x".into(), line: Some(12) }));
        for bad in [json!({}), json!({"path": ""}), json!({"path": 5}), json!({"path": "/x", "line": 0}), json!({"path": "/x", "line": 1.5}), json!({"path": "/x", "line": "3"}), json!({"path": "/x", "extra": 1}), json!({"path": "a\u{0}b"}), json!({"path": "x".repeat(MAX_PATH_CHARS + 1)})] {
            assert!(parse_call(&call(bad.clone())).is_err(), "{bad}");
        }
        let other = json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "fetch", "arguments": {}}});
        assert!(parse_call(&other).is_err());
    }

    #[test]
    fn a_refusal_never_echoes_the_value() {
        let secret = "sk-canary-value-0123456789";
        let e = parse_call(&call(json!({"path": "/x", secret: 1}))).unwrap_err();
        assert!(!e.contains(secret), "{e}");
        let e = parse_call(&call(json!({"path": 1, "line": secret}))).unwrap_err();
        assert!(!e.contains(secret), "{e}");
    }

    #[test]
    fn rows_name_the_file_only() {
        assert_eq!(row_title(&json!({"path": "/home/u/proj/data/out.json"})), "Open out.json");
        assert_eq!(row_title(&json!({"path": "C:\\Users\\u\\out.json"})), "Open out.json");
        assert_eq!(row_done(&json!({"path": "out.json"}), false), "Opened out.json");
        assert_eq!(row_done(&json!({"path": "out.json"}), true), "Could not open out.json");
        assert_eq!(row_title(&json!({})), "Open a file");
        // a hidden character is shown, never kept
        assert!(!row_title(&json!({"path": "a\u{202E}b.json"})).contains('\u{202E}'));
    }

    #[test]
    fn answers_have_the_mcp_shape() {
        let ok = tool_result(&json!(3), &json!({"opened": "/x"}));
        assert_eq!(ok["result"]["content"][0]["text"], "{\"opened\":\"/x\"}");
        let err = tool_error(&json!("a"), "not_found", NOT_FOUND);
        assert_eq!(err["result"]["isError"], true);
        assert_eq!(err["id"], "a");
        assert_eq!(call_id(&json!({"id": [1]})), Value::Null);
    }
}

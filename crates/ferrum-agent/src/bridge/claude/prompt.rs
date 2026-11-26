//! ACP prompt content blocks → Claude Code user-message content blocks.

use serde_json::{Value, json};

/// Per-prompt cap on the text Ferrum forwards (the CLI and the model have their own).
pub const MAX_PROMPT_BYTES: usize = 16 << 20;

const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// `file:///a/b%20c` → `/a/b c` (other URIs are returned as they are).
pub fn uri_to_path(uri: &str) -> String {
    let Some(rest) = uri.strip_prefix("file://") else { return uri.to_string() };
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(b) = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    let mut p = String::from_utf8_lossy(&out).into_owned();
    // file:///C:/x on Windows
    if p.len() > 2 && p.as_bytes()[0] == b'/' && p.as_bytes()[2] == b':' {
        p.remove(0);
    }
    p
}

/// A fence longer than any backtick run in `text`.
fn fence(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

/// Convert an ACP `prompt` array. Unknown block types become a short text note (never
/// dropped silently).
pub fn to_claude_content(prompt: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut budget = MAX_PROMPT_BYTES;
    for b in prompt.iter().take(1024) {
        let block = match b.get("type").and_then(Value::as_str).unwrap_or("") {
            "text" => {
                let t = b.get("text").and_then(Value::as_str).unwrap_or("");
                if t.trim().is_empty() {
                    continue;
                }
                json!({ "type": "text", "text": t })
            }
            "image" => {
                let mime = b.get("mimeType").and_then(Value::as_str).unwrap_or("");
                match b.get("data").and_then(Value::as_str) {
                    Some(d) if IMAGE_TYPES.contains(&mime) => {
                        json!({ "type": "image", "source": { "type": "base64", "media_type": mime, "data": d } })
                    }
                    _ => match b.get("uri").and_then(Value::as_str) {
                        Some(u) => json!({ "type": "text", "text": format!("[image: {}]", uri_to_path(u)) }),
                        None => json!({ "type": "text", "text": format!("[an image of type {mime} was attached but cannot be sent]") }),
                    },
                }
            }
            "audio" => json!({ "type": "text", "text": "[an audio clip was attached but cannot be sent]" }),
            "resource_link" => {
                let uri = b.get("uri").and_then(Value::as_str).unwrap_or("");
                json!({ "type": "text", "text": format!("@{}", uri_to_path(uri)) })
            }
            "resource" => {
                let r = b.get("resource").cloned().unwrap_or(Value::Null);
                let path = uri_to_path(r.get("uri").and_then(Value::as_str).unwrap_or(""));
                match r.get("text").and_then(Value::as_str) {
                    Some(t) => {
                        let f = fence(t);
                        let nl = if t.ends_with('\n') { "" } else { "\n" };
                        json!({ "type": "text", "text": format!("Contents of {path}:\n{f}\n{t}{nl}{f}") })
                    }
                    None => json!({ "type": "text", "text": format!("@{path}") }),
                }
            }
            other => json!({ "type": "text", "text": format!("[an attachment of type {} was not sent]", other.chars().take(40).collect::<String>()) }),
        };
        let n = serde_json::to_vec(&block).map(|v| v.len()).unwrap_or(usize::MAX);
        if n > budget {
            out.push(json!({ "type": "text", "text": "[further attachments were too large to send]" }));
            break;
        }
        budget -= n;
        out.push(block);
    }
    out
}

/// The stream-json line for one user turn.
pub fn user_line(content: Vec<Value>) -> String {
    json!({ "type": "user", "message": { "role": "user", "content": content }, "parent_tool_use_id": null }).to_string()
}

/// A user message for a running turn (`priority`: `now` | `next` | `later`).
pub fn user_line_with_priority(content: Vec<Value>, priority: &str) -> String {
    json!({ "type": "user", "message": { "role": "user", "content": content }, "parent_tool_use_id": null, "priority": priority }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_are_converted() {
        let p = vec![
            json!({"type":"text","text":"fix it"}),
            json!({"type":"resource","resource":{"uri":"file:///w/a%20b.rs","text":"x ``` y"}}),
            json!({"type":"resource_link","uri":"file:///w/c.rs","name":"c.rs"}),
            json!({"type":"image","mimeType":"image/png","data":"AAAA"}),
            json!({"type":"image","mimeType":"image/tiff","data":"AAAA"}),
            json!({"type":"text","text":"  "}),
            json!({"type":"hologram"}),
        ];
        let c = to_claude_content(&p);
        assert_eq!(c.len(), 6);
        assert_eq!(c[0], json!({"type":"text","text":"fix it"}));
        assert_eq!(c[1]["text"], "Contents of /w/a b.rs:\n````\nx ``` y\n````");
        assert_eq!(c[2]["text"], "@/w/c.rs");
        assert_eq!(c[3], json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}));
        assert!(c[4]["text"].as_str().unwrap().contains("cannot be sent"));
        assert!(c[5]["text"].as_str().unwrap().contains("hologram"));
        let l: Value = serde_json::from_str(&user_line(c)).unwrap();
        assert_eq!(l["type"], "user");
        assert_eq!(l["message"]["role"], "user");
        assert!(l["parent_tool_use_id"].is_null());
        assert_eq!(uri_to_path("file:///C:/x/y"), "C:/x/y");
        assert_eq!(uri_to_path("file:///a%"), "/a%");
        assert_eq!(uri_to_path("https://x"), "https://x");
    }
}

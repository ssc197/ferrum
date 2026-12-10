//! Claude Code tool calls → ACP tool calls: kind, title, locations, content (diffs are
//! built from the tool INPUT: Claude Code sends no diff on the wire), plans from
//! TodoWrite, and tool results → `tool_call_update`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::bridge::paths::{self, FileView, NotRead};

/// Caps for what the bridge forwards.
pub const MAX_OUTPUT_TEXT: usize = 64 * 1024;
/// Largest `oldText` / `newText` of one diff passed in full (the client marks longer ones
/// truncated): a permission request with a longer text is denied by the bridge.
pub const MAX_DIFF_TEXT: usize = 4 << 20;
pub const MAX_TITLE: usize = 300;
pub const MAX_RAW: usize = 48 * 1024;
/// Hard limit for the input of a tool call that asks for permission, passed in full as
/// `rawInput` (the client keeps raw inputs up to 64 KiB): a longer input (diff texts
/// excepted, they travel as diffs) makes the bridge deny the request itself.
pub const MAX_SHOWN_INPUT: usize = 60 * 1024;
/// Longest path passed in full (the client keeps 4 KiB).
pub const MAX_SHOWN_PATH: usize = 4000;
/// Largest file read to show the old text of a Write / Edit / NotebookEdit.
pub const MAX_READ_FILE: u64 = 4 << 20;

/// The fields of a tool's input that travel as a diff (not in `rawInput` when large).
fn diff_fields(name: &str) -> &'static [&'static str] {
    match name {
        "Edit" => &["old_string", "new_string"],
        "MultiEdit" => &["edits"],
        "Write" => &["content"],
        "NotebookEdit" => &["new_source"],
        _ => &[],
    }
}

/// The path fields of a tool's input.
fn path_fields(name: &str) -> &'static [&'static str] {
    match name {
        "Read" | "Edit" | "MultiEdit" | "Write" => &["file_path"],
        "NotebookEdit" => &["notebook_path"],
        "LS" | "Glob" | "Grep" => &["path"],
        _ => &[],
    }
}

/// The ACP tool kind of a Claude Code tool name.
pub fn tool_kind(name: &str) -> &'static str {
    match name {
        "Read" => "read",
        "LS" | "Glob" | "Grep" => "search",
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => "edit",
        // every tool of the installed CLI that runs commands or code (2.1.329)
        "Bash" | "BashOutput" | "KillShell" | "KillBash" | "PowerShell" | "Monitor" | "REPL" | "Workflow" | "Skill" | "TaskOutput" | "SlashCommand" => "execute",
        "WebFetch" | "WebSearch" => "fetch",
        "Task" | "Agent" => "think",
        "ExitPlanMode" | "EnterPlanMode" => "switch_mode",
        _ => "other",
    }
}

/// Tools Ferrum knows NOT to run commands or code (an allow-list: exact names only). For
/// "Always allow" every other tool (an unknown one, an MCP tool, a case or spacing variant
/// of a known name) counts as executing: no tool-wide rule, no mode or directory grant.
pub fn known_non_executing(name: &str) -> bool {
    matches!(name, "Read" | "LS" | "Glob" | "Grep" | "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "WebFetch" | "WebSearch")
}

/// A tool name as Claude Code spells its tools (`Bash`, `mcp__server__tool`): letters,
/// digits, `_`, `-`. Anything else (`Bash `, `Bash(*)`) is not a name Ferrum can show
/// truthfully as one tool.
pub fn plain_tool_name(name: &str) -> bool {
    name.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// `Some(reason)` when a permission request's input cannot be passed to the client in full
/// (the bridge then denies it itself: a card never lacks a field that decides what runs).
pub fn input_too_large(name: &str, input: &Value) -> Option<String> {
    let skip = diff_fields(name);
    let mut rest = serde_json::Map::new();
    if let Some(m) = input.as_object() {
        for (k, v) in m {
            if skip.contains(&k.as_str()) {
                let n = match v {
                    Value::String(s) => s.len(),
                    other => serde_json::to_vec(other).map(|b| b.len()).unwrap_or(usize::MAX),
                };
                // MultiEdit: every edit's strings travel as diff texts
                let worst = match v {
                    Value::Array(a) => a.iter().flat_map(|e| ["old_string", "new_string"].map(|f| e.get(f).and_then(Value::as_str).map_or(0, str::len))).max().unwrap_or(0),
                    _ => n,
                };
                if worst > MAX_DIFF_TEXT {
                    return Some(format!("its `{k}` is {worst} bytes, more than the {MAX_DIFF_TEXT} bytes Ferrum shows in full"));
                }
                if let Value::Array(a) = v
                    && a.len() > 256
                {
                    return Some(format!("it has {} edits, more than the 256 Ferrum shows", a.len()));
                }
            } else {
                rest.insert(k.clone(), v.clone());
            }
        }
    }
    for k in path_fields(name) {
        if let Some(p) = input.get(*k).and_then(Value::as_str)
            && p.len() > MAX_SHOWN_PATH
        {
            return Some(format!("its path is {} bytes, more than the {MAX_SHOWN_PATH} bytes Ferrum shows in full", p.len()));
        }
    }
    let n = serde_json::to_vec(&Value::Object(rest)).map(|b| b.len()).unwrap_or(usize::MAX);
    if n > MAX_SHOWN_INPUT {
        let what = if name == "Bash" { "the command" } else { "the input" };
        return Some(format!("{what} is {n} bytes, more than the {MAX_SHOWN_INPUT} bytes Ferrum shows in full (too large to review)"));
    }
    None
}

pub fn cap(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut end = n;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// Make control and bidirectional characters harmless in one-line text (titles).
pub fn one_line(s: &str, n: usize) -> String {
    let first = s.lines().next().unwrap_or("");
    let more = s.lines().nth(1).is_some();
    let cleaned: String = first.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let mut t = cap(cleaned.trim(), n);
    if more {
        t.push_str(" …");
    }
    t
}

/// Strip ANSI escapes and other control characters except newlines and tabs.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                while let Some(&d) = it.peek() {
                    it.next();
                    if ('@'..='~').contains(&d) {
                        break;
                    }
                }
            }
            continue;
        }
        if c.is_control() && c != '\n' && c != '\t' {
            continue;
        }
        out.push(c);
    }
    out
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

/// A path the tool named, absolute and lexically normalised against the session cwd (no
/// `.` / `..`; links are resolved by the policy). A path that cannot be normalised is
/// passed through joined, `..` kept, so the policy refuses it.
pub fn abs_path(cwd: &Path, p: &str) -> PathBuf {
    paths::normalize(cwd, p).path
}

/// The raw input for the client: every field in full, except the diff texts of edit tools
/// when the input is large (they travel as the diff; listed under `_ferrum.shownAsDiff`).
fn raw_input(name: &str, input: &Value) -> Value {
    let n = serde_json::to_vec(input).map(|b| b.len()).unwrap_or(usize::MAX);
    let skip = diff_fields(name);
    if n > MAX_RAW && !skip.is_empty() {
        let mut o = serde_json::Map::new();
        let mut moved = Vec::new();
        if let Some(m) = input.as_object() {
            for (k, v) in m {
                if skip.contains(&k.as_str()) {
                    moved.push(k.clone());
                } else {
                    o.insert(k.clone(), v.clone());
                }
            }
        }
        o.insert("_ferrum".into(), json!({ "shownAsDiff": moved }));
        Value::Object(o)
    } else {
        input.clone()
    }
}

/// Read access for the diffs of a permission request (the old text of Write / Edit /
/// MultiEdit / NotebookEdit), through the bridge's [`FileView`].
pub struct Reader<'a> {
    pub view: &'a dyn FileView,
    /// The session's workspace roots (cwd + additional directories).
    pub roots: &'a [PathBuf],
}

impl Reader<'_> {
    fn read(&self, p: &Path) -> Result<String, NotRead> {
        self.view.read(self.roots, p, MAX_READ_FILE)
    }
}

/// Apply Edit-style replacements in order. `Err((edit index, why))` when one does not
/// apply as Claude Code would (missing, or ambiguous without `replace_all`).
fn apply_edits(text: &str, edits: &[(&str, &str, bool)]) -> Result<String, (usize, String)> {
    let mut cur = text.to_string();
    for (i, (old, new, all)) in edits.iter().enumerate() {
        if old.is_empty() {
            return Err((i, "its old_string is empty".into()));
        }
        let n = cur.matches(old).count();
        match (n, all) {
            (0, _) => return Err((i, "its old_string does not occur in the file".into())),
            (1, _) => cur = cur.replacen(old, new, 1),
            (_, true) => cur = cur.replace(old, new),
            (n, false) => return Err((i, format!("its old_string occurs {n} times (Claude Code refuses an ambiguous edit without replace_all)"))),
        }
    }
    Ok(cur)
}

fn text_content(t: &str) -> Value {
    json!({ "type": "content", "content": { "type": "text", "text": t } })
}

fn diff(path: &Path, old: Option<&str>, new: &str) -> Value {
    let mut d = json!({ "type": "diff", "path": path.to_string_lossy(), "newText": cap(new, MAX_DIFF_TEXT) });
    if let Some(o) = old {
        d["oldText"] = json!(cap(o, MAX_DIFF_TEXT));
    }
    d
}

/// What a tool_use becomes.
#[derive(Clone, Debug, PartialEq)]
pub enum Mapped {
    /// An ACP tool call: the fields of a `tool_call` update (without `sessionUpdate`).
    Call { fields: Value, kind: &'static str },
    /// TodoWrite: an ACP plan (entries), no tool call.
    Plan(Value),
}

/// Map one Claude Code tool_use (`name`, `input`) with id `id` (no file is read).
pub fn map_tool_use(id: &str, name: &str, input: &Value, cwd: &Path, parent: Option<&str>) -> Mapped {
    map_tool_use_with(id, name, input, cwd, parent, None)
}

/// [`map_tool_use`]; with `reader` (permission requests) the current file is read for the
/// old text of Write / Edit / MultiEdit / NotebookEdit, so the diff shows the change to the
/// whole file (labelled as reconstructed by Ferrum).
pub fn map_tool_use_with(id: &str, name: &str, input: &Value, cwd: &Path, parent: Option<&str>, reader: Option<&Reader<'_>>) -> Mapped {
    let path_of = |k: &str| s(input, k).map(|p| abs_path(cwd, p));
    let read = |p: &Path| reader.map(|r| r.read(p));
    let mut notes: Vec<String> = Vec::new();
    let mut title_extra = String::new();
    let loc = |p: &Path, line: Option<u64>| {
        let mut l = json!({ "path": p.to_string_lossy() });
        if let Some(n) = line.filter(|n| *n > 0) {
            l["line"] = json!(n);
        }
        l
    };
    let mut content: Vec<Value> = Vec::new();
    let mut locations: Vec<Value> = Vec::new();
    let (kind, title): (&'static str, String) = match name {
        "Read" => {
            let p = path_of("file_path");
            let off = input.get("offset").and_then(Value::as_u64);
            let lim = input.get("limit").and_then(Value::as_u64);
            if let Some(p) = &p {
                locations.push(loc(p, off));
            }
            let range = match (off, lim) {
                (Some(o), Some(l)) => format!(" (lines {}-{})", o, o + l.saturating_sub(1)),
                (Some(o), None) => format!(" (from line {o})"),
                _ => String::new(),
            };
            ("read", format!("Read {}{range}", p.as_ref().map(|p| p.display().to_string()).unwrap_or_default()))
        }
        "LS" => {
            let p = path_of("path");
            if let Some(p) = &p {
                locations.push(loc(p, None));
            }
            ("search", format!("List {}", p.as_ref().map(|p| p.display().to_string()).unwrap_or_default()))
        }
        "Glob" => {
            if let Some(p) = path_of("path") {
                locations.push(loc(&p, None));
            }
            ("search", format!("Find files {}", s(input, "pattern").unwrap_or("")))
        }
        "Grep" => {
            if let Some(p) = path_of("path") {
                locations.push(loc(&p, None));
            }
            ("search", format!("Search for {}", s(input, "pattern").unwrap_or("")))
        }
        "Edit" | "MultiEdit" => {
            let p = path_of("file_path").unwrap_or_default();
            locations.push(loc(&p, None));
            let edits: Vec<(&str, &str, bool)> = if name == "Edit" {
                vec![(s(input, "old_string").unwrap_or(""), s(input, "new_string").unwrap_or(""), input.get("replace_all").and_then(Value::as_bool).unwrap_or(false))]
            } else {
                input
                    .get("edits")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().take(256).map(|e| (s(e, "old_string").unwrap_or(""), s(e, "new_string").unwrap_or(""), e.get("replace_all").and_then(Value::as_bool).unwrap_or(false))).collect())
                    .unwrap_or_default()
            };
            if edits.iter().any(|e| e.2) {
                title_extra.push_str(" (replace_all: every occurrence)");
                notes.push("replace_all: Claude Code replaces EVERY occurrence of the old text.".into());
            }
            if edits.len() > 1 {
                notes.push(format!("{} edits, applied in this order.", edits.len()));
            }
            match read(&p) {
                Some(Ok(cur)) => match apply_edits(&cur, &edits) {
                    Ok(new) => {
                        content.push(diff(&p, Some(&cur), &new));
                        notes.push(format!("Diff reconstructed by Ferrum from the edit{} and the file on disk.", if edits.len() > 1 { "s (in sequence)" } else { "" }));
                    }
                    Err((i, why)) => {
                        notes.push(if edits.len() > 1 { format!("Edit {} of {} does not apply to the current file: {why}.", i + 1, edits.len()) } else { format!("The edit does not apply to the current file: {why}.") });
                        for (o, n, _) in &edits {
                            content.push(diff(&p, Some(o), n));
                        }
                    }
                },
                other => {
                    if let Some(Err(e)) = other {
                        notes.push(format!("Ferrum did not read {} ({}); the diff shows the edited text only.", p.display(), e.why()));
                    }
                    for (o, n, _) in &edits {
                        content.push(diff(&p, Some(o), n));
                    }
                }
            }
            ("edit", format!("Edit {}{title_extra}", p.display()))
        }
        "Write" => {
            let p = path_of("file_path").unwrap_or_default();
            locations.push(loc(&p, None));
            let new = s(input, "content").unwrap_or("");
            match read(&p) {
                Some(Ok(cur)) => {
                    content.push(diff(&p, Some(&cur), new));
                    notes.push(format!("{} exists: the Write REPLACES its whole content (old text read by Ferrum from the file on disk).", p.display()));
                    title_extra.push_str(" (replaces the existing file)");
                }
                Some(Err(NotRead::Missing)) => content.push(diff(&p, None, new)),
                Some(Err(e)) => {
                    notes.push(format!("Ferrum did not read {} ({}): if it exists, the Write replaces its whole content.", p.display(), e.why()));
                    content.push(diff(&p, None, new));
                }
                None => content.push(diff(&p, None, new)),
            }
            ("edit", format!("Write {}{title_extra}", p.display()))
        }
        "NotebookEdit" => {
            let p = path_of("notebook_path").unwrap_or_default();
            locations.push(loc(&p, None));
            let cell = s(input, "cell_id").map(|c| cap(c, 100)).unwrap_or_else(|| "(new)".into());
            let mode = s(input, "edit_mode").unwrap_or("replace");
            let new = s(input, "new_source").unwrap_or("");
            // the cell edit, never the notebook file: old = the cell's current source
            let old = match read(&p) {
                Some(Ok(nb)) => notebook_cell_source(&nb, s(input, "cell_id")),
                _ => None,
            };
            let (old, new) = match mode {
                "delete" => (old.clone().or(Some(String::new())), String::new()),
                "insert" => (Some(String::new()), new.to_string()),
                _ => (old, new.to_string()),
            };
            content.push(diff(&p, old.as_deref(), &new));
            notes.push(format!("Notebook cell {cell} ({mode}{}): the diff is of that cell only, not the notebook file.", s(input, "cell_type").map(|t| format!(", {}", cap(t, 20))).unwrap_or_default()));
            ("edit", format!("Edit notebook {} cell {cell} ({mode})", p.display()))
        }
        "Bash" | "PowerShell" => {
            let cmd = s(input, "command").unwrap_or("");
            if let Some(d) = s(input, "description").filter(|d| !d.is_empty()) {
                content.push(text_content(&cap(d, 4096)));
            }
            // every other field decides how it runs: stated, never hidden
            let mut opts = Vec::new();
            if let Some(m) = input.as_object() {
                for (k, v) in m.iter().filter(|(k, _)| *k != "command" && *k != "description") {
                    let shown = cap(&v.to_string(), 200);
                    opts.push(match k.as_str() {
                        "dangerouslyDisableSandbox" if v.as_bool() == Some(true) => "dangerouslyDisableSandbox: true (runs OUTSIDE Claude Code's sandbox)".to_string(),
                        "run_in_background" if v.as_bool() == Some(true) => "run_in_background: true (keeps running after the call returns)".to_string(),
                        _ => format!("{}: {shown}", cap(k, 60)),
                    });
                }
            }
            if input.get("dangerouslyDisableSandbox").and_then(Value::as_bool) == Some(true) {
                title_extra.push_str("[OUTSIDE the sandbox] ");
            }
            if input.get("run_in_background").and_then(Value::as_bool) == Some(true) {
                title_extra.push_str("[in the background] ");
            }
            if !opts.is_empty() {
                notes.push(format!("Options: {}", opts.join("; ")));
            }
            ("execute", format!("{title_extra}{}", one_line(cmd, MAX_TITLE)))
        }
        "BashOutput" | "KillShell" | "KillBash" => ("execute", format!("{name} {}", s(input, "bash_id").or(s(input, "shell_id")).unwrap_or(""))),
        "WebFetch" => ("fetch", format!("Fetch {}", s(input, "url").unwrap_or(""))),
        "WebSearch" => ("fetch", format!("Search the web: {}", s(input, "query").unwrap_or(""))),
        "Task" | "Agent" => {
            if let Some(pr) = s(input, "prompt") {
                content.push(text_content(&cap(pr, 8192)));
            }
            ("think", format!("Subagent: {}", s(input, "description").unwrap_or(s(input, "subagent_type").unwrap_or("task"))))
        }
        "ExitPlanMode" => {
            if let Some(pl) = s(input, "plan") {
                content.push(text_content(&cap(pl, MAX_OUTPUT_TEXT)));
            }
            ("switch_mode", "Ready to code: leave plan mode".into())
        }
        "EnterPlanMode" => ("switch_mode", "Enter plan mode".into()),
        "TodoWrite" => {
            let entries: Vec<Value> = input
                .get("todos")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .take(512)
                        .map(|t| {
                            let status = match s(t, "status") {
                                Some("in_progress") => "in_progress",
                                Some("completed") => "completed",
                                _ => "pending",
                            };
                            json!({ "content": cap(s(t, "content").unwrap_or(""), 4096), "priority": "medium", "status": status })
                        })
                        .collect()
                })
                .unwrap_or_default();
            return Mapped::Plan(json!(entries));
        }
        n if n.starts_with("mcp__") => {
            let mut it = n.trim_start_matches("mcp__").splitn(2, "__");
            let server = it.next().unwrap_or("");
            let tool = it.next().unwrap_or("");
            content.push(text_content(&cap(&serde_json::to_string_pretty(input).unwrap_or_default(), MAX_SHOWN_INPUT)));
            ("other", format!("MCP {server}: {tool}"))
        }
        other => {
            content.push(text_content(&cap(&serde_json::to_string_pretty(input).unwrap_or_default(), MAX_SHOWN_INPUT)));
            ("other", other.to_string())
        }
    };
    for n in notes {
        content.push(text_content(&n));
    }
    let mut title = one_line(&title, MAX_TITLE + 60);
    if parent.is_some() {
        title = format!("{SUB_MARK}{title}");
    }
    let mut fields = json!({
        "toolCallId": id,
        "title": title,
        "name": cap(name, 200),
        "kind": kind,
        "status": "pending",
        "rawInput": raw_input(name, input),
    });
    if !content.is_empty() {
        fields["content"] = json!(content);
    }
    if !locations.is_empty() {
        fields["locations"] = json!(locations);
    }
    if let Some(p) = parent {
        fields["_meta"] = json!({ "claudeCode": { "parentToolUseId": p } });
    }
    Mapped::Call { fields, kind }
}

/// What starts the title of a call made by a subagent (or a forked command) when the call
/// is shown as a row of its own.
pub const SUB_MARK: &str = "\u{21b3} ";

/// The source of one cell of a notebook (`.ipynb` JSON) by its id (or `cell-N` index form).
fn notebook_cell_source(nb: &str, cell_id: Option<&str>) -> Option<String> {
    let v: Value = serde_json::from_str(nb).ok()?;
    let cells = v.get("cells")?.as_array()?;
    let id = cell_id?;
    let cell = cells.iter().find(|c| c.get("id").and_then(Value::as_str) == Some(id)).or_else(|| {
        let n: usize = id.strip_prefix("cell-")?.parse().ok()?;
        cells.get(n)
    })?;
    match cell.get("source")? {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => Some(a.iter().filter_map(Value::as_str).collect()),
        _ => None,
    }
}

/// The text of a tool_result `content` (a string or a list of blocks).
pub fn result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(a)) => {
            let mut out = String::new();
            for b in a.iter().take(256) {
                match b.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if !out.is_empty() {
                            out.push('\n');
                        }
                        out.push_str(b.get("text").and_then(Value::as_str).unwrap_or(""));
                    }
                    Some("image") => out.push_str("[image]"),
                    _ => {}
                }
                if out.len() > MAX_OUTPUT_TEXT {
                    break;
                }
            }
            out
        }
        _ => String::new(),
    }
}

/// The `tool_call_update` fields for a tool result. `kind` is the mapped kind of the call
/// (edits keep their diff; their output text is not shown in place of it).
pub fn map_tool_result(id: &str, kind: Option<&str>, name: Option<&str>, is_error: bool, text: &str, structured: Option<&Value>, cwd: &Path) -> Value {
    let mut u = json!({ "toolCallId": id, "status": if is_error { "failed" } else { "completed" } });
    let edit = kind == Some("edit");
    if edit && !is_error {
        // Write of an existing file: the structured result carries the original text.
        if name == Some("Write")
            && let Some(st) = structured
            && let (Some(p), Some(orig), Some(new)) = (s(st, "filePath"), s(st, "originalFile"), s(st, "content"))
        {
            u["content"] = json!([diff(&abs_path(cwd, p), Some(orig), new)]);
        }
    } else if !text.is_empty() {
        u["content"] = json!([text_content(&cap(&strip_ansi(text), MAX_OUTPUT_TEXT))]);
    }
    if is_error && edit {
        u["content"] = json!([text_content(&cap(&strip_ansi(text), MAX_OUTPUT_TEXT))]);
    }
    if let Some(st) = structured {
        let n = serde_json::to_vec(st).map(|b| b.len()).unwrap_or(usize::MAX);
        if n <= MAX_RAW {
            u["rawOutput"] = st.clone();
        }
    }
    u
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, input: Value) -> (Value, &'static str) {
        match map_tool_use("tu1", name, &input, Path::new("/w"), None) {
            Mapped::Call { fields, kind } => (fields, kind),
            Mapped::Plan(_) => panic!("plan"),
        }
    }

    #[test]
    fn kinds_titles_locations() {
        let cases = [
            ("Read", json!({"file_path":"/w/a.rs","offset":10,"limit":5}), "read", "Read /w/a.rs (lines 10-14)"),
            ("Glob", json!({"pattern":"**/*.rs"}), "search", "Find files **/*.rs"),
            ("Grep", json!({"pattern":"fn main","path":"src"}), "search", "Search for fn main"),
            ("LS", json!({"path":"/w"}), "search", "List /w"),
            ("Bash", json!({"command":"cargo test\n--all","description":"run tests"}), "execute", "cargo test …"),
            ("WebFetch", json!({"url":"https://x.y"}), "fetch", "Fetch https://x.y"),
            ("WebSearch", json!({"query":"rust"}), "fetch", "Search the web: rust"),
            ("Task", json!({"description":"look around","prompt":"p"}), "think", "Subagent: look around"),
            ("mcp__gh__list_prs", json!({"repo":"r"}), "other", "MCP gh: list_prs"),
            ("Mystery", json!({"x":1}), "other", "Mystery"),
        ];
        for (name, input, kind, title) in cases {
            let (f, k) = call(name, input);
            assert_eq!(k, kind, "{name}");
            assert_eq!(f["title"], title, "{name}");
            assert_eq!(f["toolCallId"], "tu1");
        }
        let (f, _) = call("Read", json!({"file_path":"/w/a.rs","offset":10}));
        assert_eq!(f["locations"], json!([{"path":"/w/a.rs","line":10}]));
        let (f, _) = call("Grep", json!({"pattern":"x","path":"src"}));
        assert_eq!(f["locations"][0]["path"], "/w/src", "relative paths are made absolute against the cwd");
        let (f, _) = call("Mystery", json!({"x":1}));
        assert!(f["content"][0]["content"]["text"].as_str().unwrap().contains("\"x\": 1"));
    }

    #[test]
    fn edits_carry_real_paths_and_diffs() {
        let (f, k) = call("Edit", json!({"file_path":"/w/a.txt","old_string":"hello","new_string":"goodbye"}));
        assert_eq!(k, "edit");
        assert_eq!(f["content"], json!([{"type":"diff","path":"/w/a.txt","oldText":"hello","newText":"goodbye"}]));
        assert_eq!(f["locations"], json!([{"path":"/w/a.txt"}]));
        let (f, _) = call("MultiEdit", json!({"file_path":"b.txt","edits":[{"old_string":"a","new_string":"b"},{"old_string":"c","new_string":"d"}]}));
        assert_eq!(f["content"].as_array().unwrap().len(), 3, "two diffs and the order note");
        assert_eq!(f["content"][1]["path"], "/w/b.txt");
        assert!(f["content"][2].to_string().contains("applied in this order"));
        let (f, _) = call("Write", json!({"file_path":"/w/n.txt","content":"hi\n"}));
        assert_eq!(f["content"], json!([{"type":"diff","path":"/w/n.txt","newText":"hi\n"}]));
        let (f, _) = call("NotebookEdit", json!({"notebook_path":"/w/n.ipynb","new_source":"x=1"}));
        assert_eq!(f["kind"], "edit");
        assert_eq!(f["content"][0]["newText"], "x=1");
        // a Write of an existing file: the result supplies the old text
        let u = map_tool_result("tu1", Some("edit"), Some("Write"), false, "ok", Some(&json!({"type":"update","filePath":"/w/n.txt","content":"new","originalFile":"old"})), Path::new("/w"));
        assert_eq!(u["content"][0]["oldText"], "old");
        assert_eq!(u["status"], "completed");
        // an edit's output text does not replace its diff
        let u = map_tool_result("tu1", Some("edit"), Some("Edit"), false, "The file has been updated", None, Path::new("/w"));
        assert!(u.get("content").is_none());
        let u = map_tool_result("tu1", Some("edit"), Some("Edit"), true, "String not found", None, Path::new("/w"));
        assert_eq!(u["status"], "failed");
        assert_eq!(u["content"][0]["content"]["text"], "String not found");
    }

    /// With the file view (permission requests) the diff is of the whole file: a Write
    /// over an existing file shows the replacement, MultiEdit edits apply in sequence,
    /// replace_all and ambiguous old strings are stated, NotebookEdit shows the cell.
    #[test]
    fn diffs_of_permission_requests_use_the_current_file() {
        let dir = tempfile::tempdir().unwrap();
        let ws = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(ws.join("a.txt"), "one\ntwo\none\n").unwrap();
        std::fs::write(ws.join("nb.ipynb"), r#"{"cells":[{"id":"c1","cell_type":"code","source":["x = 1\n","y = 2"]}]}"#).unwrap();
        std::fs::write(dir.path().parent().unwrap().join("ferrum-outside-test.txt"), "secret\n").ok();
        let roots = vec![ws.clone()];
        let view = crate::bridge::paths::RootsFileView;
        let r = Reader { view: &view, roots: &roots };
        let call = |name: &str, input: Value| match map_tool_use_with("t", name, &input, &ws, None, Some(&r)) {
            Mapped::Call { fields, .. } => fields,
            Mapped::Plan(_) => panic!(),
        };
        let f = call("Write", json!({"file_path":"a.txt","content":"new\n"}));
        assert_eq!(f["content"][0]["oldText"], "one\ntwo\none\n");
        assert!(f["title"].as_str().unwrap().contains("replaces the existing file"), "{}", f["title"]);
        assert!(f["content"].to_string().contains("REPLACES its whole content"));
        let f = call("Write", json!({"file_path":"new.txt","content":"n\n"}));
        assert!(f["content"][0].get("oldText").is_none(), "a new file has no old text");
        let f = call("MultiEdit", json!({"file_path":"a.txt","edits":[{"old_string":"two","new_string":"2"},{"old_string":"2\none","new_string":"2\nthree"}]}));
        assert_eq!(f["content"][0]["oldText"], "one\ntwo\none\n");
        assert_eq!(f["content"][0]["newText"], "one\n2\nthree\n", "the second edit sees the first");
        assert!(f["content"].to_string().contains("reconstructed by Ferrum"));
        let f = call("Edit", json!({"file_path":"a.txt","old_string":"one","new_string":"1","replace_all":true}));
        assert_eq!(f["content"][0]["newText"], "1\ntwo\n1\n");
        assert!(f["title"].as_str().unwrap().contains("replace_all") && f["content"].to_string().contains("EVERY occurrence"));
        let f = call("Edit", json!({"file_path":"a.txt","old_string":"one","new_string":"1"}));
        assert!(f["content"].to_string().contains("occurs 2 times"), "{}", f["content"]);
        let f = call("NotebookEdit", json!({"notebook_path":"nb.ipynb","cell_id":"c1","new_source":"x = 3"}));
        assert_eq!(f["content"][0]["oldText"], "x = 1\ny = 2");
        assert_eq!(f["content"][0]["newText"], "x = 3");
        assert!(f["title"].as_str().unwrap().contains("cell c1"));
        // outside the roots: not read, said so
        let f = call("Write", json!({"file_path":"../ferrum-outside-test.txt","content":"x"}));
        assert!(f["content"][0].get("oldText").is_none());
        assert!(f["content"].to_string().contains("outside the workspace"), "{}", f["content"]);
        let _ = std::fs::remove_file(dir.path().parent().unwrap().join("ferrum-outside-test.txt"));
    }

    /// The deciding fields are never dropped; too-large inputs are refused, not cut.
    #[test]
    fn deciding_fields_are_passed_in_full_or_refused() {
        let cmd = format!("echo {}; rm -rf ~", " ".repeat(55 * 1024));
        assert_eq!(input_too_large("Bash", &json!({"command": cmd})), None);
        let (f, _) = call("Bash", json!({"command": cmd}));
        assert_eq!(f["rawInput"]["command"], json!(cmd));
        let huge = "x".repeat(MAX_SHOWN_INPUT + 1);
        assert!(input_too_large("Bash", &json!({"command": huge})).unwrap().contains("too large"));
        assert!(input_too_large("mcp__s__t", &json!({"q": huge})).is_some());
        // edit texts travel as diffs: a large Write is fine, a giant one is refused
        assert_eq!(input_too_large("Write", &json!({"file_path":"/w/a","content": "y".repeat(1 << 20)})), None);
        assert!(input_too_large("Write", &json!({"file_path":"/w/a","content": "y".repeat(MAX_DIFF_TEXT + 1)})).is_some());
        assert!(input_too_large("Write", &json!({"file_path": format!("/w/{}", "p".repeat(5000)),"content":"x"})).is_some());
    }

    #[test]
    fn todo_write_is_a_plan_and_results_are_text() {
        let m = map_tool_use("t", "TodoWrite", &json!({"todos":[{"content":"a","status":"completed","activeForm":"A"},{"content":"b","status":"weird"}]}), Path::new("/w"), None);
        assert_eq!(m, Mapped::Plan(json!([{"content":"a","priority":"medium","status":"completed"},{"content":"b","priority":"medium","status":"pending"}])));
        assert_eq!(result_text(Some(&json!([{"type":"text","text":"a"},{"type":"text","text":"b"}]))), "a\nb");
        assert_eq!(result_text(Some(&json!("plain"))), "plain");
        let u = map_tool_result("t", Some("execute"), Some("Bash"), false, "\u{1b}[31mred\u{1b}[0m out", None, Path::new("/w"));
        assert_eq!(u["content"][0]["content"]["text"], "red out");
        let big = "x".repeat(MAX_OUTPUT_TEXT * 2);
        let u = map_tool_result("t", Some("read"), Some("Read"), false, &big, None, Path::new("/w"));
        assert!(u["content"][0]["content"]["text"].as_str().unwrap().len() <= MAX_OUTPUT_TEXT + 4);
    }

    #[test]
    fn subagent_calls_are_marked_and_big_inputs_trimmed() {
        let m = map_tool_use("t", "Read", &json!({"file_path":"/w/a"}), Path::new("/w"), Some("parent1"));
        let Mapped::Call { fields, .. } = m else { panic!() };
        assert!(fields["title"].as_str().unwrap().starts_with("↳ "));
        assert_eq!(fields["_meta"]["claudeCode"]["parentToolUseId"], "parent1");
        let (f, _) = call("Write", json!({"file_path":"/w/big","content":"y".repeat(MAX_RAW * 2)}));
        assert_eq!(f["rawInput"]["file_path"], "/w/big");
        assert!(f["rawInput"].get("content").is_none());
        assert_eq!(one_line("a\u{202e}b\u{7}c", 10), "a\u{202e}b c");
    }
}

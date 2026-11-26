//! Cloud routines: Codex Cloud tasks through `codex cloud` (codex-cli 0.145.0, from its
//! `--help` only) and the read-only listing of Claude Code's own (claude.ai) routines.
//!
//! `codex cloud --help`: "[EXPERIMENTAL] Browse tasks from Codex Cloud and apply changes
//! locally"; `list [--env <ENV_ID>] [--limit <N>] [--cursor <CURSOR>] [--json]` ("--json
//! Emit JSON instead of plain text"), `status <TASK_ID>`, `diff [--attempt <N>] <TASK_ID>`
//! ("Show the unified diff for a Codex Cloud task"), `apply [--attempt <N>] <TASK_ID>`
//! ("Apply the diff for a Codex Cloud task locally"), `exec --env <ENV_ID> [--attempts
//! <ATTEMPTS>] [--branch <BRANCH>] [QUERY]` ("Submit a new Codex Cloud task without
//! launching the TUI"). Only `list` has `--json`; its field names are not in the help:
//! the parser takes an array or `{"tasks": [...]}` with `id` (required), `title`, `status`,
//! `updated_at`, `environment_label`, `url` and the diff numbers under `summary` /
//! `diff_stats` (names found in the binary's strings), and shows the raw text otherwise.
//!
//! Claude Code has no command for its cloud routines (claude 2.1.332: no `schedule` /
//! `routines` subcommand), so "Refresh" asks Claude Code itself: ONE `claude -p` call in
//! Plan mode in the user's home, a fixed prompt, a budget cap, and a strict parser of its
//! answer; anything else is shown as raw text. Ferrum never sees claude.ai credentials.

use serde_json::Value;

/// One Codex Cloud task (`codex cloud list --json`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CloudTask {
    pub id: String,
    pub title: String,
    pub status: String,
    pub updated: Option<String>,
    pub environment: Option<String>,
    pub url: Option<String>,
    /// (files, lines added, lines removed) when listed.
    pub stats: Option<(u64, u64, u64)>,
}

pub fn list_args(env: Option<&str>) -> Vec<String> {
    let mut v: Vec<String> = ["cloud", "list", "--json", "--limit", "20"].iter().map(|s| s.to_string()).collect();
    if let Some(e) = env.filter(|e| !e.is_empty()) {
        v.extend(["--env".into(), e.into()]);
    }
    v
}

pub fn status_args(id: &str) -> Vec<String> {
    vec!["cloud".into(), "status".into(), id.into()]
}

pub fn diff_args(id: &str) -> Vec<String> {
    vec!["cloud".into(), "diff".into(), id.into()]
}

pub fn apply_args(id: &str) -> Vec<String> {
    vec!["cloud".into(), "apply".into(), id.into()]
}

/// `codex cloud exec --env <env> [--branch <b>] [--attempts <n>] <prompt>`.
pub fn exec_args(env: &str, branch: Option<&str>, attempts: u32, prompt: &str) -> Vec<String> {
    let mut v: Vec<String> = vec!["cloud".into(), "exec".into(), "--env".into(), env.into()];
    if let Some(b) = branch.filter(|b| !b.is_empty()) {
        v.extend(["--branch".into(), b.into()]);
    }
    if attempts > 1 {
        v.extend(["--attempts".into(), attempts.to_string()]);
    }
    // the prompt is one argument (never through a shell); `--` keeps a prompt starting with
    // `-` from being read as an option
    v.push("--".into());
    v.push(prompt.into());
    v
}

/// Is `id` a task id Ferrum passes on a command line (no option, no spaces)?
pub fn valid_task_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && !id.starts_with('-') && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
}

fn s(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| v.get(*k).and_then(|x| x.as_str().map(str::to_string).or_else(|| x.as_i64().map(|n| n.to_string()))))
}

/// Parse `codex cloud list --json`. `Err`: the text is not that JSON (shown raw).
pub fn parse_list(out: &str) -> Result<Vec<CloudTask>, String> {
    let v: Value = serde_json::from_str(out.trim()).map_err(|e| format!("not JSON: {e}"))?;
    let arr = match &v {
        Value::Array(a) => a,
        Value::Object(o) => o.get("tasks").or_else(|| o.get("items")).and_then(Value::as_array).ok_or("no `tasks` list in the JSON")?,
        _ => return Err("unexpected JSON".into()),
    };
    let mut tasks = Vec::new();
    for t in arr {
        let id = s(t, &["id", "task_id"]).filter(|i| valid_task_id(i)).ok_or("a task without an id")?;
        let stats = ["summary", "diff_stats"].iter().find_map(|k| {
            let d = t.get(*k)?;
            let n = |ks: &[&str]| ks.iter().find_map(|k| d.get(*k).and_then(Value::as_u64));
            Some((n(&["files_changed", "files_modified", "files"]).unwrap_or(0), n(&["lines_added", "added"]).unwrap_or(0), n(&["lines_removed", "removed"]).unwrap_or(0)))
        });
        let status = match t.get("status") {
            Some(Value::String(x)) => x.clone(),
            Some(Value::Object(o)) => o.get("state").or_else(|| o.get("status")).and_then(Value::as_str).unwrap_or("").to_string(),
            _ => String::new(),
        };
        tasks.push(CloudTask {
            title: s(t, &["title", "name"]).unwrap_or_default(),
            status,
            updated: s(t, &["updated_at", "updatedAt", "created_at"]),
            environment: s(t, &["environment_label", "environment", "environment_id"]),
            url: s(t, &["url"]),
            stats,
            id,
        });
    }
    Ok(tasks)
}

/// The task id `codex cloud exec` printed (a URL `.../tasks/<id>`, "Submitted as <id>", or
/// a `task_...` word).
pub fn parse_exec(out: &str) -> Option<String> {
    let words: Vec<&str> = out.split_whitespace().collect();
    for (i, w) in words.iter().enumerate() {
        let w = w.trim_matches(|c: char| c == '.' || c == ',' || c == '"' || c == '\'' || c == '`');
        if let Some(p) = w.find("/tasks/") {
            let id = w[p + 7..].split(['/', '?', '#']).next().unwrap_or("");
            if valid_task_id(id) {
                return Some(id.to_string());
            }
        }
        if i >= 2 && words[i - 2].eq_ignore_ascii_case("submitted") && words[i - 1] == "as" && valid_task_id(w) {
            return Some(w.to_string());
        }
        if w.starts_with("task_") && valid_task_id(w) {
            return Some(w.to_string());
        }
    }
    if let Ok(v) = serde_json::from_str::<Value>(out.trim()) {
        return s(&v, &["id", "task_id"]).filter(|i| valid_task_id(i));
    }
    None
}

/// A user-facing reason for a failed `codex cloud` command.
pub fn failure_reason(code: i32, stdout: &str, stderr: &str) -> String {
    let all = format!("{stderr}\n{stdout}").to_lowercase();
    if all.contains("unrecognized subcommand") || all.contains("unexpected argument 'cloud'") || all.contains("no such command") {
        return "This Codex does not offer `codex cloud` (it needs codex-cli 0.145 or later).".into();
    }
    if all.contains("not logged in") || all.contains("not signed in") || all.contains("login") && all.contains("codex login") || all.contains("401") || all.contains("unauthorized") {
        return "Codex Cloud: you are not signed in to ChatGPT in Codex. Run `codex login` in a terminal, then Refresh.".into();
    }
    if all.contains("not available") || all.contains("not enabled") || all.contains("403") || all.contains("forbidden") {
        return "Codex Cloud is not available for this account.".into();
    }
    let first = stderr.lines().chain(stdout.lines()).map(str::trim).find(|l| !l.is_empty()).unwrap_or("no output");
    format!("`codex cloud` failed (exit code {code}): {first}")
}

/// One file of a unified diff: its path and its hunks applied to `before`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffFile {
    pub path: String,
    pub created: bool,
    pub deleted: bool,
    /// The diff text of this file.
    pub text: String,
}

/// Split a unified (git) diff into files.
pub fn split_diff(diff: &str) -> Vec<DiffFile> {
    let mut out: Vec<DiffFile> = Vec::new();
    let mut cur: Option<DiffFile> = None;
    let strip = |p: &str| -> String { p.trim().trim_start_matches("a/").trim_start_matches("b/").to_string() };
    for line in diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(c) = cur.take() {
                out.push(c);
            }
            let rest = rest.trim();
            let path = rest.split(' ').next_back().map(strip).unwrap_or_default();
            cur = Some(DiffFile { path, created: false, deleted: false, text: String::new() });
        } else if line.starts_with("--- ") && cur.is_none() {
            cur = Some(DiffFile { path: String::new(), created: false, deleted: false, text: String::new() });
        }
        if let Some(c) = cur.as_mut() {
            if let Some(p) = line.strip_prefix("+++ ") {
                let p = p.trim();
                if p == "/dev/null" {
                    c.deleted = true;
                } else {
                    c.path = strip(p);
                }
            } else if line.strip_prefix("--- ").is_some_and(|p| p.trim() == "/dev/null") || line.starts_with("new file mode") {
                c.created = true;
            } else if line.starts_with("deleted file mode") {
                c.deleted = true;
            }
            c.text.push_str(line);
        }
    }
    if let Some(c) = cur {
        out.push(c);
    }
    out.retain(|f| !f.path.is_empty());
    out
}

/// Apply one file's hunks to `before` (exact context; `Err` when it does not apply).
pub fn apply_hunks(before: &str, file_diff: &str) -> Result<String, String> {
    let old: Vec<&str> = before.split_inclusive('\n').collect();
    let mut out: Vec<String> = Vec::new();
    let mut pos = 0usize;
    let mut lines = file_diff.split_inclusive('\n').peekable();
    while let Some(l) = lines.next() {
        if !l.starts_with("@@") {
            continue;
        }
        let start: usize = l.split_whitespace().nth(1).and_then(|r| r.trim_start_matches('-').split(',').next()).and_then(|n| n.parse().ok()).ok_or("bad hunk header")?;
        let at = start.saturating_sub(1);
        if at < pos || at > old.len() {
            return Err("the hunks do not fit the file".into());
        }
        out.extend(old[pos..at].iter().map(|s| s.to_string()));
        pos = at;
        while let Some(h) = lines.peek() {
            if h.starts_with("@@") || h.starts_with("diff --git") {
                break;
            }
            let h = lines.next().unwrap_or_default();
            if h.starts_with("\\") {
                // "\ No newline at end of file": the previous line has no newline
                if let Some(last) = out.last_mut()
                    && last.ends_with('\n')
                {
                    last.pop();
                }
                continue;
            }
            let (tag, text) = h.split_at(1.min(h.len()));
            let text = if text.ends_with('\n') || h.is_empty() { text.to_string() } else { format!("{text}\n") };
            match tag {
                " " | "" => {
                    if old.get(pos).map(|s| s.trim_end_matches('\n')) != Some(text.trim_end_matches('\n')) {
                        return Err(format!("the context at line {} does not match", pos + 1));
                    }
                    out.push(old[pos].to_string());
                    pos += 1;
                }
                "-" => {
                    if old.get(pos).map(|s| s.trim_end_matches('\n')) != Some(text.trim_end_matches('\n')) {
                        return Err(format!("the removed line {} does not match", pos + 1));
                    }
                    pos += 1;
                }
                "+" => out.push(text),
                _ => {}
            }
        }
    }
    out.extend(old[pos.min(old.len())..].iter().map(|s| s.to_string()));
    Ok(out.concat())
}

// ------------------------------------------------------------------ Claude Code (claude.ai)

/// The fixed prompt of "Refresh" (asks for JSON only; nothing may be changed).
pub const CLAUDE_LIST_PROMPT: &str = "List my scheduled Claude Code routines (the cloud routines that /schedule manages) using your own tools. Answer with ONLY a JSON array and nothing else (no prose, no code fence): [{\"name\": string, \"schedule\": string, \"next_run\": string or null, \"last_status\": string or null}]. If there are none, answer []. Do not create, change, run or delete anything.";

/// Spending cap of one Refresh (`--max-budget-usd`, "Maximum dollar amount to spend on API
/// calls (only works with --print)").
pub const CLAUDE_BUDGET_USD: &str = "0.25";

/// The argv after the program: print mode, Plan, JSON result, no session kept, the user's
/// settings only, no MCP servers, nothing that writes or runs commands, prompts denied.
pub fn claude_list_args(help: &str) -> Vec<String> {
    let mut v: Vec<String> = ["-p", "--permission-mode", "plan", "--output-format", "json", "--no-session-persistence", "--setting-sources", "user", "--strict-mcp-config", "--disallowedTools", "Bash,Edit,Write,NotebookEdit"].iter().map(|s| s.to_string()).collect();
    if help.contains("--permission-prompts") {
        v.extend(["--permission-prompts".into(), "none".into()]);
    }
    if help.contains("--max-budget-usd") {
        v.extend(["--max-budget-usd".into(), CLAUDE_BUDGET_USD.into()]);
    }
    v.push("--".into());
    v.push(CLAUDE_LIST_PROMPT.into());
    v
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeRoutine {
    pub name: String,
    pub schedule: String,
    pub next_run: Option<String>,
    pub last_status: Option<String>,
}

/// What a Refresh brought back.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeListing {
    /// `Err(raw text)`: the answer was not exactly the JSON asked for.
    pub routines: Result<Vec<ClaudeRoutine>, String>,
    pub cost_usd: Option<f64>,
}

/// Parse `claude -p --output-format json` output: the `result` text must be exactly a
/// JSON array of `{name, schedule, next_run, last_status}` objects.
pub fn parse_claude_list(stdout: &str) -> ClaudeListing {
    let outer: Value = match serde_json::from_str(stdout.trim()) {
        Ok(v) => v,
        Err(_) => return ClaudeListing { routines: Err(stdout.to_string()), cost_usd: None },
    };
    let cost = outer.get("total_cost_usd").and_then(Value::as_f64);
    let Some(text) = outer.get("result").and_then(Value::as_str) else { return ClaudeListing { routines: Err(stdout.to_string()), cost_usd: cost } };
    if outer.get("is_error").and_then(Value::as_bool) == Some(true) {
        return ClaudeListing { routines: Err(text.to_string()), cost_usd: cost };
    }
    ClaudeListing { routines: strict(text).ok_or_else(|| text.to_string()), cost_usd: cost }
}

fn strict(text: &str) -> Option<Vec<ClaudeRoutine>> {
    let v: Value = serde_json::from_str(text.trim()).ok()?;
    let mut out = Vec::new();
    for e in v.as_array()? {
        let o = e.as_object()?;
        if o.keys().any(|k| !["name", "schedule", "next_run", "last_status"].contains(&k.as_str())) {
            return None;
        }
        let opt = |k: &str| -> Option<Option<String>> {
            match o.get(k) {
                None | Some(Value::Null) => Some(None),
                Some(Value::String(s)) => Some(Some(s.clone())),
                _ => None,
            }
        };
        out.push(ClaudeRoutine { name: o.get("name")?.as_str()?.to_string(), schedule: o.get("schedule")?.as_str()?.to_string(), next_run: opt("next_run")?, last_status: opt("last_status")? });
    }
    Some(out)
}

/// The chat request of "Ask Claude Code to change..." (the user edits and sends it).
pub fn change_request(name: &str) -> String {
    format!("Change my scheduled Claude Code routine \u{201c}{name}\u{201d}: ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_cloud_list_and_exec() {
        let out = r#"{"tasks":[{"id":"task_e_1","url":"https://chatgpt.com/codex/tasks/task_e_1","title":"Fix flaky test","status":"ready","updated_at":"2026-11-26T08:00:00Z","environment_label":"ferrum","summary":{"files_changed":2,"lines_added":10,"lines_removed":3}},{"id":"task_e_2","title":"Docs","status":"pending"}],"cursor":null}"#;
        let t = parse_list(out).unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].stats, Some((2, 10, 3)));
        assert_eq!(t[0].environment.as_deref(), Some("ferrum"));
        assert_eq!(t[1].status, "pending");
        assert!(parse_list("Not JSON").is_err());
        assert!(parse_list(r#"[{"id":"--evil"}]"#).is_err(), "an id that looks like an option is refused");
        assert_eq!(parse_exec("Submitted as task_e_9 (https://chatgpt.com/codex/tasks/task_e_9)").as_deref(), Some("task_e_9"));
        assert_eq!(parse_exec("https://chatgpt.com/codex/tasks/abc123?x=1").as_deref(), Some("abc123"));
        assert_eq!(exec_args("env_1", Some("main"), 2, "-rm everything"), ["cloud", "exec", "--env", "env_1", "--branch", "main", "--attempts", "2", "--", "-rm everything"]);
        assert_eq!(list_args(None), ["cloud", "list", "--json", "--limit", "20"]);
        assert!(failure_reason(1, "", "Error: Not signed in. Please run codex login").contains("not signed in"));
        assert!(failure_reason(2, "", "error: unrecognized subcommand 'cloud'").contains("does not offer"));
    }

    #[test]
    fn diff_split_and_apply() {
        let diff = "diff --git a/src/a.txt b/src/a.txt\nindex 1..2 100644\n--- a/src/a.txt\n+++ b/src/a.txt\n@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n three\ndiff --git a/new.txt b/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+hello\n";
        let f = split_diff(diff);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].path, "src/a.txt");
        assert!(f[1].created);
        assert_eq!(apply_hunks("one\ntwo\nthree\nfour\n", &f[0].text).unwrap(), "one\nTWO\nthree\nfour\n");
        assert_eq!(apply_hunks("", &f[1].text).unwrap(), "hello\n");
        assert!(apply_hunks("one\nzwei\nthree\n", &f[0].text).is_err());
    }

    #[test]
    fn claude_listing_is_strict_with_a_raw_fallback() {
        let ok = r#"{"type":"result","subtype":"success","is_error":false,"result":"[{\"name\":\"Daily digest\",\"schedule\":\"Weekdays at 09:00\",\"next_run\":\"2026-11-27T09:00:00Z\",\"last_status\":\"success\"}]","total_cost_usd":0.012}"#;
        let l = parse_claude_list(ok);
        assert_eq!(l.routines.as_ref().unwrap()[0].name, "Daily digest");
        assert_eq!(l.cost_usd, Some(0.012));
        let fenced = r#"{"type":"result","result":"```json\n[]\n```"}"#;
        assert_eq!(parse_claude_list(fenced).routines, Err("```json\n[]\n```".into()));
        let extra = r#"{"type":"result","result":"[{\"name\":\"x\",\"schedule\":\"y\",\"cmd\":\"rm\"}]"}"#;
        assert!(parse_claude_list(extra).routines.is_err());
        let prose = r#"{"type":"result","result":"I could not find any routines."}"#;
        assert_eq!(parse_claude_list(prose).routines, Err("I could not find any routines.".into()));
        assert!(parse_claude_list("garbage").routines.is_err());
        let a = claude_list_args("--permission-prompts\n--max-budget-usd");
        assert!(a.windows(2).any(|w| w == ["--permission-mode", "plan"]));
        assert!(a.windows(2).any(|w| w == ["--permission-prompts", "none"]));
        assert_eq!(a.last().map(String::as_str), Some(CLAUDE_LIST_PROMPT));
        assert!(crate::launchguard::forbidden_in(&a).is_none());
    }
}

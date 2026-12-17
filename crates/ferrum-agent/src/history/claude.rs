//! Claude Code's own session store for one folder, read bounded and read-only.
//!
//! Layout (verified on this machine, Claude Code 2.1.x): `<claude dir>/projects/<name>/`
//! holds one `<session uuid>.jsonl` per session (and a `<uuid>/` folder for its
//! subagents, never read). `<name>` is the folder's absolute path with every character
//! that is not an ASCII letter or digit replaced by `-` (`/home/u/vscode` ->
//! `-home-u-vscode`, `/tmp/.tmpQt4aaB/ws` -> `-tmp--tmpQt4aaB-ws`); a name longer than 200
//! characters is cut there and followed by `-<hash>` (the directories with that prefix are
//! looked at, and only files whose recorded `cwd` is this folder are taken).
//!
//! Every session of the folder is listed, whoever started it (Ferrum, `claude` in a
//! terminal). The `cwd` is the directory as the starting shell spelled it: on Windows
//! (`C:\Users\u\proj` -> `C--Users-u-proj`) it is compared in any letter case, with either
//! separator and without a trailing one; a folder reached through a link may be recorded under
//! each of its spellings ([`Place::folders`]); one folder's sessions may be in two stores (a
//! WSL folder opened on Windows: Windows' and the distribution's).
//!
//! Lines are JSON objects with a `type`: `user` / `assistant` (`message.content`: a string
//! or blocks `text`, `thinking`, `tool_use`, `tool_result`), `ai-title` (`aiTitle`),
//! `custom-title` (`customTitle`), `summary` (`summary`), and many bookkeeping types that
//! are ignored. `isSidechain` lines (subagents) and `isMeta` lines are not shown.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use ferrum_platform::winpath;

use super::{Item, LIST_MAX, Listing, Summary, TEXT_MAX, TITLE_MAX, Transcript, cap, is_uuid, one_line, parse_iso_ms};
use crate::bridge::claude::tools::{Mapped, map_tool_use, result_text, strip_ansi};

/// Bytes read from the start and from the end of a session file for its summary.
pub const EDGE_BYTES: u64 = 64 * 1024;
/// A transcript reads at most this many bytes (the newest part of a bigger file).
pub const READ_MAX: u64 = 8 << 20;
/// Directory entries looked at, at most.
const SCAN_MAX: usize = 20_000;
/// Claude Code cuts longer directory names (and appends a hash).
const NAME_MAX: usize = 200;

/// The store's directory name for `folder` (before the length cut).
pub fn encode_dir(folder: &str) -> String {
    folder.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// A Windows path (`C:\x`, `c:/x`, `\\server\share\x`, `\\?\C:\x`): compared the way Windows
/// names files (any letter case, either separator, no trailing separator).
fn windows_shaped(p: &str) -> bool {
    let w = winpath::parse(p);
    w.is_absolute() && matches!(w.prefix, winpath::Prefix::Drive(_) | winpath::Prefix::Unc { .. })
}

/// `folder` as Claude Code spells a working directory: a Windows path in its display form
/// (`C:\Users\u\proj`, no verbatim prefix, no trailing separator), any other path without a
/// trailing `/`.
fn spelled(folder: &str) -> String {
    if windows_shaped(folder) {
        return winpath::display(&winpath::parse(folder));
    }
    let t = folder.trim_end_matches('/');
    if t.is_empty() { folder.to_string() } else { t.to_string() }
}

/// Does the `cwd` a session recorded name `folder`? Windows paths: in any letter case, with
/// either separator, with or without a trailing separator; other paths: exactly (a trailing
/// `/` aside).
pub fn same_folder(recorded: &str, folder: &str) -> bool {
    if windows_shaped(recorded) && windows_shaped(folder) {
        return winpath::eq(recorded, folder);
    }
    spelled(recorded) == spelled(folder)
}

/// Where a folder's sessions may be: Claude Code's directory on one host, and every
/// spelling of the folder a session there may have recorded as its `cwd` (the first is the
/// folder's own: tool paths of a transcript are shown relative to it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub claude_dir: PathBuf,
    pub folders: Vec<String>,
}

impl Place {
    pub fn new(claude_dir: &Path, folder: &str) -> Place {
        Place { claude_dir: claude_dir.to_path_buf(), folders: vec![folder.to_string()] }
    }

    fn matches(&self, cwd: &str) -> bool {
        self.folders.iter().any(|f| same_folder(cwd, f))
    }
}

/// Is `p` a real directory (not a symbolic link)?
fn real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// The store directories that may hold `folder`'s sessions (real directories only).
pub fn project_dirs(claude_dir: &Path, folder: &str) -> Vec<PathBuf> {
    // (a linked ~/.claude itself is the user's own choice and is used; no link inside it is)
    let projects = claude_dir.join("projects");
    if !real_dir(&projects) {
        return Vec::new();
    }
    let name = encode_dir(&spelled(folder));
    // a Windows store names one folder in any letter case (`C--Users-u-proj` and
    // `c--users-u-Proj` are one directory there)
    let any_case = windows_shaped(folder);
    if name.len() <= NAME_MAX {
        let d = projects.join(&name);
        if real_dir(&d) {
            return vec![d];
        }
        if !any_case {
            return Vec::new();
        }
    }
    let prefix = if name.len() <= NAME_MAX { None } else { Some(format!("{}-", &name[..NAME_MAX])) };
    let Ok(rd) = std::fs::read_dir(&projects) else { return Vec::new() };
    rd.take(SCAN_MAX)
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name().to_str().is_some_and(|n| match &prefix {
                Some(p) if any_case => n.len() > p.len() && n.is_char_boundary(p.len()) && n[..p.len()].eq_ignore_ascii_case(p),
                Some(p) => n.starts_with(p.as_str()),
                None => n.eq_ignore_ascii_case(&name),
            })
        })
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

/// The store directories of every spelling of `place`'s folder (each once).
fn place_dirs(place: &Place) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for f in &place.folders {
        for d in project_dirs(&place.claude_dir, f) {
            if !out.contains(&d) {
                out.push(d);
            }
        }
    }
    out
}

/// Open a regular file without following a link at the last component.
fn open_nofollow(p: &Path) -> std::io::Result<std::fs::File> {
    let m = std::fs::symlink_metadata(p)?;
    if !m.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    o.open(p)
}

/// What one session file says about itself.
#[derive(Debug, Default)]
struct Facts {
    cwd: Option<String>,
    first_ms: Option<i64>,
    first_user: Option<String>,
    ai_title: Option<String>,
    custom_title: Option<String>,
    summary: Option<String>,
    users: u32,
    parsed: u32,
    other_folder: bool,
}

/// The visible text of a user message, `None` for messages the user did not type
/// (meta lines, tool results, command output).
fn user_text(v: &Value) -> Option<String> {
    if v.get("isMeta").and_then(Value::as_bool) == Some(true) || v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let c = v.get("message")?.get("content")?;
    let raw = match c {
        Value::String(s) => s.clone(),
        Value::Array(a) => {
            let t: Vec<&str> = a.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("text")).filter_map(|b| b.get("text").and_then(Value::as_str)).collect();
            if t.is_empty() {
                return None;
            }
            t.join("\n")
        }
        _ => return None,
    };
    clean_user(&raw)
}

/// Claude Code wraps slash commands and their output in tags: a command shows as
/// `/name args`, its output and reminders are not user messages.
fn clean_user(raw: &str) -> Option<String> {
    let t = raw.trim();
    // (`<task-notification>`: what Claude Code tells the model when a background task ended)
    if t.is_empty() || t.starts_with("<local-command-") || t.starts_with("<system-reminder>") || t.starts_with("<task-notification>") || t.starts_with("[Request interrupted") {
        return None;
    }
    if t.starts_with("<command-") {
        let tag = |name: &str| {
            let open = format!("<{name}>");
            let close = format!("</{name}>");
            let i = t.find(&open)? + open.len();
            let j = t[i..].find(&close)? + i;
            Some(t[i..j].trim().to_string())
        };
        let name = tag("command-name")?;
        let args = tag("command-args").unwrap_or_default();
        return Some(if args.is_empty() { name } else { format!("{name} {args}") });
    }
    Some(t.to_string())
}

fn note_line(f: &mut Facts, v: &Value, place: &Place) {
    if !v.is_object() {
        return;
    }
    f.parsed += 1;
    if let Some(c) = v.get("cwd").and_then(Value::as_str)
        && f.cwd.is_none()
    {
        f.cwd = Some(c.to_string());
        if !place.matches(c) {
            f.other_folder = true;
        }
    }
    if f.first_ms.is_none() {
        f.first_ms = v.get("timestamp").and_then(Value::as_str).and_then(parse_iso_ms);
    }
    match v.get("type").and_then(Value::as_str) {
        Some("user") => {
            if let Some(t) = user_text(v) {
                f.users += 1;
                if f.first_user.is_none() {
                    f.first_user = Some(one_line(&t, TITLE_MAX));
                }
            }
        }
        Some("ai-title") => f.ai_title = v.get("aiTitle").and_then(Value::as_str).map(|s| one_line(s, TITLE_MAX)).filter(|s| !s.is_empty()).or(f.ai_title.take()),
        Some("custom-title") => f.custom_title = v.get("customTitle").and_then(Value::as_str).map(|s| one_line(s, TITLE_MAX)).filter(|s| !s.is_empty()).or(f.custom_title.take()),
        Some("summary") => f.summary = v.get("summary").and_then(Value::as_str).map(|s| one_line(s, TITLE_MAX)).filter(|s| !s.is_empty()).or(f.summary.take()),
        _ => {}
    }
}

/// Complete lines of a read window: `cut_start` drops the first (partial) line, `cut_end`
/// the last.
fn lines_of(buf: &[u8], cut_start: bool, cut_end: bool) -> Vec<&[u8]> {
    let mut parts: Vec<&[u8]> = buf.split(|b| *b == b'\n').collect();
    if cut_end {
        parts.pop();
    }
    if cut_start && !parts.is_empty() {
        parts.remove(0);
    }
    parts.into_iter().filter(|l| !l.iter().all(u8::is_ascii_whitespace)).collect()
}

/// Why a file was not listed.
enum Skip {
    Unreadable,
    TooLarge,
    Empty,
    OtherFolder,
}

fn summarize(path: &Path, id: &str, len: u64, mtime_ms: i64, place: &Place) -> Result<Summary, Skip> {
    let mut f = open_nofollow(path).map_err(|_| Skip::Unreadable)?;
    let whole = len <= EDGE_BYTES * 2;
    let mut head = Vec::new();
    (&mut f).take(if whole { EDGE_BYTES * 2 } else { EDGE_BYTES }).read_to_end(&mut head).map_err(|_| Skip::Unreadable)?;
    let mut facts = Facts::default();
    let head_lines = lines_of(&head, false, !whole && !head.ends_with(b"\n"));
    let mut bad = 0u32;
    for l in &head_lines {
        match serde_json::from_slice::<Value>(l) {
            Ok(v) => note_line(&mut facts, &v, place),
            Err(_) => bad += 1,
        }
    }
    if !whole {
        let mut tail = Vec::new();
        if f.seek(SeekFrom::Start(len.saturating_sub(EDGE_BYTES))).is_ok() {
            let _ = (&mut f).take(EDGE_BYTES).read_to_end(&mut tail);
        }
        let mut t = Facts::default();
        for l in lines_of(&tail, true, false) {
            if let Ok(v) = serde_json::from_slice::<Value>(l) {
                note_line(&mut t, &v, place);
            }
        }
        // the newest titles win; the start of the file names the folder and the time
        facts.ai_title = t.ai_title.or(facts.ai_title);
        facts.custom_title = t.custom_title.or(facts.custom_title);
        facts.summary = t.summary.or(facts.summary);
        if facts.cwd.is_none() {
            facts.cwd = t.cwd;
            facts.other_folder = t.other_folder;
        }
        if facts.first_user.is_none() {
            facts.first_user = t.first_user;
        }
        if facts.first_ms.is_none() {
            facts.first_ms = t.first_ms;
        }
        // a first line longer than the head (a pasted image, say): the end of the file
        // still names the folder and the chat
        if facts.parsed == 0 && t.parsed == 0 && head_lines.is_empty() {
            return Err(Skip::TooLarge);
        }
        facts.parsed += t.parsed;
    }
    if facts.parsed == 0 {
        return Err(if bad > 0 || !head.is_empty() { Skip::Unreadable } else { Skip::Empty });
    }
    if facts.other_folder {
        return Err(Skip::OtherFolder);
    }
    let title = facts.custom_title.or(facts.ai_title).or(facts.summary).or(facts.first_user);
    let Some(title) = title else { return Err(Skip::Empty) };
    if facts.cwd.is_none() {
        // nothing in the file says which folder it belongs to
        return Err(Skip::Empty);
    }
    Ok(Summary { agent: super::CLAUDE.into(), agent_name: None, id: id.to_string(), title, created_ms: facts.first_ms.unwrap_or(mtime_ms), updated_ms: mtime_ms, messages: whole.then_some(facts.users) })
}

fn mtime_ms(m: &std::fs::Metadata) -> i64 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64)
}

/// The newest [`LIST_MAX`] sessions of `folder` in Claude Code's store at `claude_dir`.
pub fn list(claude_dir: &Path, folder: &str) -> Listing {
    list_in(&[Place::new(claude_dir, folder)])
}

/// The newest [`LIST_MAX`] sessions of a folder in all of `places` (a session id once).
pub fn list_in(places: &[Place]) -> Listing {
    let mut files: Vec<(i64, u64, String, PathBuf, usize)> = Vec::new();
    for (pi, place) in places.iter().enumerate() {
        for dir in place_dirs(place) {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.take(SCAN_MAX).filter_map(Result::ok) {
                let name = e.file_name();
                let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".jsonl")).filter(|s| is_uuid(s)) else { continue };
                // never a link (the entry's own type, not its target's)
                if !e.file_type().is_ok_and(|t| t.is_file()) {
                    continue;
                }
                let Ok(m) = std::fs::symlink_metadata(e.path()) else { continue };
                files.push((mtime_ms(&m), m.len(), id.to_string(), e.path(), pi));
            }
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
    // the same session in two places (two spellings of one directory): its newest file
    let mut seen = std::collections::HashSet::new();
    files.retain(|f| seen.insert(f.2.to_ascii_lowercase()));
    let mut out = Listing::default();
    if files.len() > LIST_MAX {
        out.notes.push(format!("Claude Code: only the newest {LIST_MAX} of {} chats are listed.", files.len()));
        files.truncate(LIST_MAX);
    }
    let (mut unreadable, mut large) = (0, 0);
    for (mt, len, id, path, pi) in files {
        match summarize(&path, &id, len, mt, &places[pi]) {
            Ok(s) => out.items.push(s),
            Err(Skip::Unreadable) => unreadable += 1,
            Err(Skip::TooLarge) => large += 1,
            Err(Skip::Empty | Skip::OtherFolder) => {}
        }
    }
    if unreadable + large > 0 {
        let n = unreadable + large;
        let mut why = Vec::new();
        if unreadable > 0 {
            why.push(format!("{unreadable} unreadable"));
        }
        if large > 0 {
            why.push(format!("{large} too large"));
        }
        out.notes.push(format!("Claude Code: {n} chat file{} not listed ({}).", if n == 1 { "" } else { "s" }, why.join(", ")));
    }
    out
}

/// The session file of `id` for `folder`, when it is there (a regular file, not a link,
/// whose content names this folder).
pub fn session_file(claude_dir: &Path, folder: &str, id: &str) -> Option<PathBuf> {
    session_file_in(&[Place::new(claude_dir, folder)], id).map(|(p, _)| p)
}

/// The session file of `id` in `places`, and the place it is in.
fn session_file_in<'a>(places: &'a [Place], id: &str) -> Option<(PathBuf, &'a Place)> {
    if !is_uuid(id) {
        return None;
    }
    for place in places {
        for dir in place_dirs(place) {
            let p = dir.join(format!("{id}.jsonl"));
            let Ok(m) = std::fs::symlink_metadata(&p) else { continue };
            if !m.is_file() {
                continue;
            }
            if summarize(&p, id, m.len(), mtime_ms(&m), place).is_ok() {
                return Some((p, place));
            }
        }
    }
    None
}

/// The transcript of session `id` of `folder` (at most [`READ_MAX`] bytes: the newest
/// part of a bigger file, with a note).
pub fn read(claude_dir: &Path, folder: &str, id: &str) -> Result<Transcript, String> {
    read_in(&[Place::new(claude_dir, folder)], id)
}

/// [`read`] of session `id` in any of `places`.
pub fn read_in(places: &[Place], id: &str) -> Result<Transcript, String> {
    let (p, place) = session_file_in(places, id).ok_or("Claude Code has no such chat for this folder.")?;
    let mut f = open_nofollow(&p).map_err(|e| format!("cannot read the chat: {e}"))?;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut t = Transcript::default();
    let cut = len > READ_MAX;
    if cut {
        f.seek(SeekFrom::Start(len - READ_MAX)).map_err(|e| e.to_string())?;
        t.notes.push(format!("The older part of this chat ({} MiB) is not shown.", (len - READ_MAX).div_ceil(1 << 20)));
    }
    let mut buf = Vec::new();
    (&mut f).take(READ_MAX).read_to_end(&mut buf).map_err(|e| format!("cannot read the chat: {e}"))?;
    let cwd = PathBuf::from(place.folders.first().map(String::as_str).unwrap_or_default());
    let mut bad = 0u32;
    let mut title: (Option<String>, Option<String>, Option<String>) = (None, None, None);
    for l in lines_of(&buf, cut, false) {
        let Ok(v) = serde_json::from_slice::<Value>(l) else {
            bad += 1;
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("custom-title") => title.0 = v.get("customTitle").and_then(Value::as_str).map(|s| one_line(s, TITLE_MAX)).or(title.0.take()),
            Some("ai-title") => title.1 = v.get("aiTitle").and_then(Value::as_str).map(|s| one_line(s, TITLE_MAX)).or(title.1.take()),
            Some("summary") => title.2 = v.get("summary").and_then(Value::as_str).map(|s| one_line(s, TITLE_MAX)).or(title.2.take()),
            Some("user") => line_user(&mut t, &v),
            Some("assistant") => line_assistant(&mut t, &v, &cwd),
            _ => {}
        }
    }
    t.title = title.0.or(title.1).or(title.2);
    if bad > 0 {
        t.notes.push(format!("{bad} line{} of the chat file could not be read.", if bad == 1 { "" } else { "s" }));
    }
    t.bound();
    Ok(t)
}

fn line_user(t: &mut Transcript, v: &Value) {
    if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        return;
    }
    if let Some(Value::Array(blocks)) = v.get("message").and_then(|m| m.get("content")) {
        for b in blocks.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result")) {
            let Some(id) = b.get("tool_use_id").and_then(Value::as_str) else { continue };
            let failed = b.get("is_error").and_then(Value::as_bool) == Some(true);
            // a subagent started in the background: its result text is a note to the model
            let launched = v.get("toolUseResult").and_then(|r| r.get("status")).and_then(Value::as_str).is_some_and(|s| s == "async_launched" || s == "remote_launched");
            let out = if launched { String::new() } else { cap(&strip_ansi(&result_text(b.get("content"))), TEXT_MAX) };
            if let Some(Item::Tool { status, output, .. }) = t.items.iter_mut().rev().find(|i| matches!(i, Item::Tool { id: x, .. } if x == id)) {
                *status = if failed { "failed".into() } else { "completed".into() };
                *output = out;
            }
        }
    }
    if let Some(text) = user_text(v) {
        t.items.push(Item::User(cap(&text, TEXT_MAX)));
    }
}

fn line_assistant(t: &mut Transcript, v: &Value, cwd: &Path) {
    if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
        return;
    }
    let Some(Value::Array(blocks)) = v.get("message").and_then(|m| m.get("content")) else { return };
    for b in blocks.iter().take(256) {
        match b.get("type").and_then(Value::as_str) {
            Some("text") => {
                let s = b.get("text").and_then(Value::as_str).unwrap_or("");
                if s.trim().is_empty() {
                    continue;
                }
                match t.items.last_mut() {
                    Some(Item::Agent(prev)) if prev.len() < TEXT_MAX => {
                        prev.push_str("\n\n");
                        prev.push_str(s);
                        *prev = cap(prev, TEXT_MAX);
                    }
                    _ => t.items.push(Item::Agent(cap(s, TEXT_MAX))),
                }
            }
            Some("thinking") => {
                let s = b.get("thinking").and_then(Value::as_str).unwrap_or("");
                if !s.trim().is_empty() {
                    t.items.push(Item::Thought(cap(s, TEXT_MAX)));
                }
            }
            Some("tool_use") => {
                let (Some(id), Some(name)) = (b.get("id").and_then(Value::as_str), b.get("name").and_then(Value::as_str)) else { continue };
                let input = b.get("input").cloned().unwrap_or(Value::Null);
                if let Mapped::Call { fields, kind } = map_tool_use(id, name, &input, cwd, None) {
                    let title = fields.get("title").and_then(Value::as_str).unwrap_or(name);
                    t.items.push(Item::Tool { id: cap(id, 200), title: one_line(title, 300), name: cap(name, 200), kind: kind.to_string(), status: "completed".into(), output: String::new() });
                }
            }
            _ => {}
        }
    }
}

/// Move session `id`'s file of `folder` to the trash (`trash`: the host's trash).
pub fn trash(claude_dir: &Path, folder: &str, id: &str, trash: &dyn Fn(&Path) -> Result<(), String>) -> Result<(), String> {
    trash_in(&[Place::new(claude_dir, folder)], id, trash)
}

/// [`trash`] of session `id` in any of `places`.
pub fn trash_in(places: &[Place], id: &str, trash: &dyn Fn(&Path) -> Result<(), String>) -> Result<(), String> {
    let (p, _) = session_file_in(places, id).ok_or("Claude Code has no such chat for this folder.")?;
    trash(&p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(v: serde_json::Value) -> String {
        format!("{v}\n")
    }

    fn session(dir: &Path, id: &str, folder: &str, prompt: &str, extra: &[serde_json::Value]) -> PathBuf {
        let mut s = line(serde_json::json!({"type": "queue-operation", "operation": "enqueue", "sessionId": id}));
        s += &line(serde_json::json!({"type": "user", "cwd": folder, "sessionId": id, "timestamp": "2026-11-20T10:00:00.000Z", "message": {"role": "user", "content": prompt}}));
        s += &line(serde_json::json!({"type": "assistant", "cwd": folder, "sessionId": id, "message": {"role": "assistant", "content": [{"type": "text", "text": "Sure."}, {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}]}}));
        s += &line(serde_json::json!({"type": "user", "cwd": folder, "sessionId": id, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "a.txt"}]}}));
        for e in extra {
            s += &line(e.clone());
        }
        let p = dir.join(format!("{id}.jsonl"));
        std::fs::write(&p, s).unwrap();
        p
    }

    const A: &str = "11111111-1111-4111-8111-111111111111";
    const B: &str = "22222222-2222-4222-8222-222222222222";

    #[test]
    fn encoding_matches_the_store() {
        assert_eq!(encode_dir("/home/me/project"), "-home-me-project");
        assert_eq!(encode_dir("/tmp/.tmpQt4aaB/ws"), "-tmp--tmpQt4aaB-ws");
        assert_eq!(encode_dir("/home/u/Projects/AI-files"), "-home-u-Projects-AI-files");
    }

    #[test]
    fn lists_titles_and_reads_a_transcript() {
        let h = tempfile::tempdir().unwrap();
        let folder = "/w/proj";
        let d = h.path().join("projects").join(encode_dir(folder));
        std::fs::create_dir_all(&d).unwrap();
        session(&d, A, folder, "fix the bug", &[serde_json::json!({"type": "ai-title", "aiTitle": "Fix the parser bug", "sessionId": A})]);
        session(&d, B, folder, "<command-name>/review</command-name><command-args>now</command-args>", &[]);
        std::fs::write(d.join("not-a-uuid.jsonl"), "{}").unwrap();
        let l = list(h.path(), folder);
        assert_eq!(l.items.len(), 2, "{l:?}");
        let a = l.items.iter().find(|s| s.id == A).unwrap();
        assert_eq!(a.title, "Fix the parser bug");
        assert_eq!(a.messages, Some(1));
        assert!(a.created_ms > 0);
        let b = l.items.iter().find(|s| s.id == B).unwrap();
        assert_eq!(b.title, "/review now");
        let t = read(h.path(), folder, A).unwrap();
        assert_eq!(t.title.as_deref(), Some("Fix the parser bug"));
        assert_eq!(t.items[0], Item::User("fix the bug".into()));
        assert_eq!(t.items[1], Item::Agent("Sure.".into()));
        assert!(matches!(&t.items[2], Item::Tool { kind, status, output, .. } if kind == "execute" && status == "completed" && output == "a.txt"), "{:?}", t.items);
        assert!(matches!(&t.items[2], Item::Tool { name, .. } if name == "Bash"), "the tool's own name is kept: {:?}", t.items);
        // another folder sees nothing; ids must be uuids
        assert!(list(h.path(), "/w/other").items.is_empty());
        assert!(read(h.path(), folder, "../x").is_err());
    }

    /// A background subagent leaves two things the user never wrote or should see: the
    /// user-role `<task-notification>` block of the cycle Claude Code starts by itself, and
    /// the internal text of the launching call's result.
    #[test]
    fn a_task_notification_and_a_background_launch_text_are_not_shown() {
        let h = tempfile::tempdir().unwrap();
        let folder = "/w/proj";
        let d = h.path().join("projects").join(encode_dir(folder));
        std::fs::create_dir_all(&d).unwrap();
        let note = "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n</task-notification>";
        session(&d, A, folder, "look around", &[
            serde_json::json!({"type": "assistant", "cwd": folder, "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "task1", "name": "Agent", "input": {"description": "Explore", "prompt": "p"}}]}}),
            serde_json::json!({"type": "user", "cwd": folder, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "task1", "content": [{"type": "text", "text": "Async agent launched successfully. agentId: a1"}]}]},
                "toolUseResult": {"status": "async_launched", "agentId": "a1"}}),
            serde_json::json!({"type": "user", "cwd": folder, "message": {"role": "user", "content": [{"type": "text", "text": note}]}}),
            serde_json::json!({"type": "user", "cwd": folder, "message": {"role": "user", "content": note}}),
        ]);
        let t = read(h.path(), folder, A).unwrap();
        let users: Vec<&Item> = t.items.iter().filter(|i| matches!(i, Item::User(_))).collect();
        assert_eq!(users, [&Item::User("look around".into())], "{:?}", t.items);
        let launch = t.items.iter().find(|i| matches!(i, Item::Tool { id, .. } if id == "task1")).unwrap();
        assert!(matches!(launch, Item::Tool { output, .. } if output.is_empty()), "{launch:?}");
        assert!(!format!("{:?}", t.items).contains("Async agent launched"));
        assert_eq!(list(h.path(), folder).items[0].messages, Some(1), "not counted as a message");
    }

    #[test]
    fn same_encoding_other_folder_is_not_listed() {
        let h = tempfile::tempdir().unwrap();
        let d = h.path().join("projects").join(encode_dir("/w/a-b"));
        std::fs::create_dir_all(&d).unwrap();
        session(&d, A, "/w/a/b", "secret of another project", &[]);
        assert!(list(h.path(), "/w/a-b").items.is_empty());
        assert!(read(h.path(), "/w/a-b", A).is_err());
        assert_eq!(list(h.path(), "/w/a/b").items.len(), 1);
    }

    #[test]
    fn huge_and_malformed_files_are_bounded_and_noted() {
        let h = tempfile::tempdir().unwrap();
        let folder = "/w/p";
        let d = h.path().join("projects").join(encode_dir(folder));
        std::fs::create_dir_all(&d).unwrap();
        // one 3 MiB line: no complete line in the first 64 KiB, nothing in the last
        let big = format!("{{\"type\":\"user\",\"cwd\":\"{folder}\",\"message\":{{\"content\":\"{}\"}}}}", "x".repeat(3 << 20));
        std::fs::write(d.join(format!("{A}.jsonl")), big).unwrap();
        std::fs::write(d.join(format!("{B}.jsonl")), "not json at all\n{broken\n").unwrap();
        let c = "33333333-3333-4333-8333-333333333333";
        // a big but well-formed file: listed, its count not taken
        let mut s = String::new();
        s += &line(serde_json::json!({"type": "user", "cwd": folder, "message": {"content": "first question"}}));
        let filler = line(serde_json::json!({"type": "assistant", "cwd": folder, "message": {"content": [{"type": "text", "text": "y".repeat(1000)}]}}));
        for _ in 0..400 {
            s += &filler;
        }
        std::fs::write(d.join(format!("{c}.jsonl")), s).unwrap();
        let l = list(h.path(), folder);
        assert_eq!(l.items.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), vec![c], "{l:?}");
        assert_eq!(l.items[0].messages, None);
        assert_eq!(l.items[0].title, "first question");
        assert!(l.notes.iter().any(|n| n.contains("unreadable")), "{:?}", l.notes);
        assert!(l.notes.iter().any(|n| n.contains("too large")), "{:?}", l.notes);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed() {
        let h = tempfile::tempdir().unwrap();
        let folder = "/w/p";
        let other = h.path().join("elsewhere");
        std::fs::create_dir_all(&other).unwrap();
        session(&other, A, folder, "linked", &[]);
        let d = h.path().join("projects").join(encode_dir(folder));
        std::fs::create_dir_all(&d).unwrap();
        std::os::unix::fs::symlink(other.join(format!("{A}.jsonl")), d.join(format!("{A}.jsonl"))).unwrap();
        assert!(list(h.path(), folder).items.is_empty());
        assert!(read(h.path(), folder, A).is_err());
        // a linked project directory is not read either
        let folder2 = "/w/q";
        std::os::unix::fs::symlink(&other, h.path().join("projects").join(encode_dir(folder2))).unwrap();
        assert!(list(h.path(), folder2).items.is_empty());
    }

    #[test]
    fn only_the_newest_hundred() {
        let h = tempfile::tempdir().unwrap();
        let folder = "/w/p";
        let d = h.path().join("projects").join(encode_dir(folder));
        std::fs::create_dir_all(&d).unwrap();
        for i in 0..105u32 {
            let id = format!("{i:08x}-0000-4000-8000-000000000000");
            session(&d, &id, folder, &format!("q{i}"), &[]);
        }
        let l = list(h.path(), folder);
        assert_eq!(l.items.len(), LIST_MAX);
        assert!(l.notes.iter().any(|n| n.contains("newest 100 of 105")), "{:?}", l.notes);
    }

    /// A session started by `claude` in a terminal, laid out as Claude Code writes it: no
    /// entry of Ferrum's own anywhere, bookkeeping lines first, a meta caveat, a `/clear`, then
    /// the conversation and its title.
    fn terminal_session(dir: &Path, id: &str, cwd: &str) {
        let mut s = line(serde_json::json!({"type": "file-history-snapshot", "messageId": "m0", "snapshot": {"messageId": "m0", "trackedFileBackups": {}, "timestamp": "2026-12-01T09:00:00.000Z"}, "isSnapshotUpdate": false}));
        s += &line(serde_json::json!({"parentUuid": null, "isSidechain": false, "userType": "external", "cwd": cwd, "sessionId": id, "version": "2.1.3", "gitBranch": "main", "type": "user", "isMeta": true, "message": {"role": "user", "content": "<local-command-caveat>Caveat: the messages below were generated by the user while running local commands.</local-command-caveat>"}, "uuid": "u0", "timestamp": "2026-12-01T09:00:00.000Z"}));
        s += &line(serde_json::json!({"parentUuid": "u0", "isSidechain": false, "userType": "external", "cwd": cwd, "sessionId": id, "version": "2.1.3", "type": "user", "message": {"role": "user", "content": "<command-name>/clear</command-name>\n<command-message>clear</command-message>\n<command-args></command-args>"}, "uuid": "u1", "timestamp": "2026-12-01T09:00:01.000Z"}));
        s += &line(serde_json::json!({"parentUuid": "u1", "isSidechain": false, "userType": "external", "cwd": cwd, "sessionId": id, "version": "2.1.3", "type": "user", "message": {"role": "user", "content": "why does the build fail"}, "uuid": "u2", "timestamp": "2026-12-01T09:00:05.000Z"}));
        s += &line(serde_json::json!({"parentUuid": "u2", "isSidechain": false, "userType": "external", "cwd": cwd, "sessionId": id, "version": "2.1.3", "type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "A missing feature flag."}]}, "uuid": "a1", "timestamp": "2026-12-01T09:00:09.000Z"}));
        s += &line(serde_json::json!({"type": "ai-title", "aiTitle": "Build failure", "sessionId": id}));
        std::fs::write(dir.join(format!("{id}.jsonl")), s).unwrap();
    }

    #[test]
    fn a_session_started_in_a_terminal_is_listed_and_read() {
        let h = tempfile::tempdir().unwrap();
        let folder = "/home/u/proj";
        let d = h.path().join("projects").join("-home-u-proj");
        std::fs::create_dir_all(&d).unwrap();
        terminal_session(&d, A, folder);
        let l = list(h.path(), folder);
        assert_eq!(l.items.len(), 1, "{l:?}");
        assert_eq!(l.items[0].title, "Build failure");
        assert_eq!(l.items[0].messages, Some(2));
        let t = read(h.path(), folder, A).unwrap();
        assert_eq!(t.items, vec![Item::User("/clear".into()), Item::User("why does the build fail".into()), Item::Agent("A missing feature flag.".into())]);
    }

    /// Windows: `claude` in cmd or PowerShell records the directory as the shell spelled it
    /// (`c:\users\u\Proj` after `cd c:\users\u\Proj`); NTFS names one folder in any case.
    #[test]
    fn windows_spellings_of_the_folder_match() {
        let h = tempfile::tempdir().unwrap();
        let folder = r"C:\Users\u\proj";
        assert_eq!(encode_dir(folder), "C--Users-u-proj");
        let d = h.path().join("projects").join("C--Users-u-proj");
        std::fs::create_dir_all(&d).unwrap();
        terminal_session(&d, A, r"c:\users\u\Proj");
        terminal_session(&d, B, "C:/Users/u/proj/");
        // another folder whose name encodes the same: never listed
        terminal_session(&d, "33333333-3333-4333-8333-333333333333", r"C:\Users-u\proj");
        let l = list(h.path(), folder);
        let mut ids: Vec<&str> = l.items.iter().map(|s| s.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, [A, B], "{l:?}");
        assert!(read(h.path(), folder, A).is_ok());
        // the folder named with a trailing separator, a lower-case drive, forward slashes
        assert_eq!(list(h.path(), r"C:\Users\u\proj\").items.len(), 2);
        assert_eq!(list(h.path(), "c:/Users/u/proj").items.len(), 2);
    }

    /// The store directory itself in another case (a store copied from Windows, or a
    /// case-sensitive directory): found by its name in any case, for a Windows folder only.
    #[test]
    fn a_windows_store_directory_in_another_case_is_found() {
        let h = tempfile::tempdir().unwrap();
        let d = h.path().join("projects").join("c--Users-u-proj");
        std::fs::create_dir_all(&d).unwrap();
        terminal_session(&d, A, r"c:\Users\u\proj");
        assert_eq!(list(h.path(), r"C:\Users\u\proj").items.len(), 1);
        // a Linux folder is matched exactly
        let p = h.path().join("projects").join("-Home-u-proj");
        std::fs::create_dir_all(&p).unwrap();
        terminal_session(&p, B, "/Home/u/proj");
        assert!(list(h.path(), "/home/u/proj").items.is_empty());
    }

    #[test]
    fn folder_comparison() {
        assert!(same_folder(r"C:\Users\u\proj", r"c:\users\U\PROJ"));
        assert!(same_folder(r"C:\Users\u\proj\", "C:/Users/u/proj"));
        assert!(same_folder(r"\\?\C:\Users\u\proj", r"C:\Users\u\proj"));
        assert!(same_folder(r"\\wsl.localhost\Ubuntu\home\u\proj", r"\\WSL.LOCALHOST\Ubuntu\home\u\proj\"));
        assert!(!same_folder(r"C:\Users\u\proj", r"C:\Users\u\proj2"));
        assert!(!same_folder(r"C:\Users\u\proj", r"D:\Users\u\proj"));
        assert!(same_folder("/home/u/proj", "/home/u/proj/"));
        assert!(!same_folder("/home/u/proj", "/home/u/Proj"));
        assert!(!same_folder("/home/u/proj", r"C:\home\u\proj"));
    }

    /// A folder opened through a link: a terminal there may have recorded the linked path or
    /// the resolved one; each spelling has its own store directory.
    #[test]
    fn every_spelling_of_a_linked_folder_is_read() {
        let h = tempfile::tempdir().unwrap();
        let (real, link) = ("/data/work/proj", "/home/u/proj");
        let dr = h.path().join("projects").join(encode_dir(real));
        let dl = h.path().join("projects").join(encode_dir(link));
        std::fs::create_dir_all(&dr).unwrap();
        std::fs::create_dir_all(&dl).unwrap();
        terminal_session(&dr, A, real);
        terminal_session(&dl, B, link);
        let place = Place { claude_dir: h.path().to_path_buf(), folders: vec![real.into(), link.into()] };
        let mut ids: Vec<String> = list_in(std::slice::from_ref(&place)).items.into_iter().map(|s| s.id).collect();
        ids.sort();
        assert_eq!(ids, [A, B]);
        assert!(read_in(std::slice::from_ref(&place), B).is_ok());
        // one spelling alone sees its own
        assert_eq!(list(h.path(), real).items.len(), 1);
    }

    /// Sessions of one folder kept in two stores (Windows and a WSL distribution): both
    /// listed, each read and trashed from its own store.
    #[test]
    fn two_stores_are_listed_together() {
        let win = tempfile::tempdir().unwrap();
        let wsl = tempfile::tempdir().unwrap();
        let dw = win.path().join("projects").join(encode_dir(r"\\wsl.localhost\Ubuntu\home\u\proj"));
        let dl = wsl.path().join("projects").join("-home-u-proj");
        std::fs::create_dir_all(&dw).unwrap();
        std::fs::create_dir_all(&dl).unwrap();
        terminal_session(&dw, A, r"\\wsl.localhost\Ubuntu\home\u\proj");
        let p = dl.join(format!("{B}.jsonl"));
        terminal_session(&dl, B, "/home/u/proj");
        let places = [Place::new(win.path(), r"\\wsl.localhost\Ubuntu\home\u\proj"), Place::new(wsl.path(), "/home/u/proj")];
        assert_eq!(list_in(&places).items.len(), 2);
        assert!(read_in(&places, B).is_ok());
        let gone = std::cell::RefCell::new(Vec::new());
        trash_in(&places, B, &|x: &Path| {
            gone.borrow_mut().push(x.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(gone.borrow().as_slice(), &[p]);
    }

    /// A first line longer than the head (a pasted image): the end of the file names the
    /// folder and the chat.
    #[test]
    fn a_huge_first_line_does_not_hide_the_chat() {
        let h = tempfile::tempdir().unwrap();
        let folder = "/w/p";
        let d = h.path().join("projects").join(encode_dir(folder));
        std::fs::create_dir_all(&d).unwrap();
        let mut s = line(serde_json::json!({"type": "user", "cwd": folder, "message": {"content": [{"type": "image", "source": {"type": "base64", "data": "A".repeat(200 * 1024)}}, {"type": "text", "text": "what is this"}]}}));
        s += &line(serde_json::json!({"type": "assistant", "cwd": folder, "timestamp": "2026-12-01T09:00:00.000Z", "message": {"content": [{"type": "text", "text": "a cat"}]}}));
        s += &line(serde_json::json!({"type": "ai-title", "aiTitle": "Image question"}));
        std::fs::write(d.join(format!("{A}.jsonl")), s).unwrap();
        let l = list(h.path(), folder);
        assert_eq!(l.items.len(), 1, "{l:?}");
        assert_eq!(l.items[0].title, "Image question");
    }

    #[test]
    fn trash_only_this_folders_file() {
        let h = tempfile::tempdir().unwrap();
        let folder = "/w/p";
        let d = h.path().join("projects").join(encode_dir(folder));
        std::fs::create_dir_all(&d).unwrap();
        let p = session(&d, A, folder, "q", &[]);
        let gone = std::cell::RefCell::new(Vec::new());
        let f = |x: &Path| {
            gone.borrow_mut().push(x.to_path_buf());
            Ok(())
        };
        assert!(trash(h.path(), "/w/other", A, &f).is_err());
        trash(h.path(), folder, A, &f).unwrap();
        assert_eq!(gone.borrow().as_slice(), &[p]);
    }
}

//! Ferrum's own chat index (one owner-only JSON file in Ferrum's state folder, never in a
//! workspace): the chats Ferrum started (agent, session id, folder, title, times), the
//! user's renames, entries removed from the list, "Clear history" per folder, and the
//! chat each folder had open (reopened after a restart). No transcript text is kept here
//! beyond a title (the first user message, one line, capped).

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};

use super::{Listing, Summary, TITLE_MAX, one_line, valid_id};

/// Entries kept, at most (the least recently updated go first).
pub const ENTRIES_MAX: usize = 2000;
const HIDDEN_MAX: usize = 5000;
const FOLDERS_MAX: usize = 500;

/// A chat Ferrum knows about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub folder: String,
    pub agent: String,
    /// The name the agent had when the chat was used (a terminal agent's configured name),
    /// so History can label chats of an agent that was later removed or renamed. Untrusted
    /// text from a file: pass through `policy::reveal` (or `mark::mark_for`) before
    /// painting; never paint raw. It never decides the agent's kind or mark.
    pub agent_name: Option<String>,
    pub id: String,
    pub title: String,
    /// The user's own title (Rename).
    pub renamed: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub messages: Option<u32>,
    /// Pinned in Agent Mode's chat list.
    pub pinned: bool,
}

/// A stored agent name is at most this many characters.
pub const AGENT_NAME_MAX: usize = 40;

/// The name trimmed and cut to [`AGENT_NAME_MAX`] characters (at a character boundary); empty
/// or white space only is none (a stored name of blanks never becomes an empty label).
fn cut_name(n: &str) -> Option<String> {
    let cut: String = n.trim().chars().take(AGENT_NAME_MAX).collect();
    Some(cut.trim_end().to_string()).filter(|n| !n.is_empty())
}

/// The whole index.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Index {
    pub entries: Vec<Entry>,
    /// (folder, agent, id) removed from the list by the user.
    pub hidden: Vec<(String, String, String)>,
    /// Per folder: chats last active at or before this time are not listed (Clear history).
    pub cleared: BTreeMap<String, i64>,
    /// Per folder: the chat that was open (agent, id).
    pub open: BTreeMap<String, (String, String)>,
    /// The chat an Agent Mode window last showed (folder, agent, id): shown again by the
    /// next Agent Mode start without a path.
    pub last: Option<(String, String, String)>,
    /// Folders removed from Agent Mode's project list ("Remove from list"): their chats stay.
    pub hidden_projects: Vec<String>,
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

impl Index {
    pub fn to_json(&self) -> Value {
        json!({
            "version": 1,
            "entries": self.entries.iter().map(|e| {
                let mut v = json!({
                    "folder": e.folder, "agent": e.agent, "id": e.id, "title": e.title, "renamed": e.renamed,
                    "created": e.created_ms, "updated": e.updated_ms, "messages": e.messages, "pinned": e.pinned,
                });
                if let Some(n) = &e.agent_name {
                    v["agentName"] = json!(n);
                }
                v
            }).collect::<Vec<_>>(),
            "hidden": self.hidden.iter().map(|(f, a, i)| json!([f, a, i])).collect::<Vec<_>>(),
            "cleared": self.cleared,
            "open": self.open.iter().map(|(f, (a, i))| (f.clone(), json!([a, i]))).collect::<serde_json::Map<_, _>>(),
            "last": self.last.as_ref().map(|(f, a, i)| json!([f, a, i])),
            "hiddenProjects": self.hidden_projects,
        })
    }

    pub fn from_json(v: &Value) -> Index {
        let mut ix = Index::default();
        for e in v.get("entries").and_then(Value::as_array).into_iter().flatten().take(ENTRIES_MAX) {
            let id = s(e, "id");
            if !valid_id(&id) {
                continue;
            }
            ix.entries.push(Entry {
                folder: s(e, "folder"),
                agent: s(e, "agent"),
                agent_name: e.get("agentName").and_then(Value::as_str).and_then(cut_name),
                id,
                title: one_line(&s(e, "title"), TITLE_MAX),
                renamed: e.get("renamed").and_then(Value::as_str).map(|t| one_line(t, TITLE_MAX)).filter(|t| !t.is_empty()),
                created_ms: e.get("created").and_then(Value::as_i64).unwrap_or(0),
                updated_ms: e.get("updated").and_then(Value::as_i64).unwrap_or(0),
                messages: e.get("messages").and_then(Value::as_u64).map(|n| n.min(u32::MAX as u64) as u32),
                pinned: e.get("pinned").and_then(Value::as_bool).unwrap_or(false),
            });
        }
        for h in v.get("hidden").and_then(Value::as_array).into_iter().flatten().take(HIDDEN_MAX) {
            if let Some([f, a, i]) = h.as_array().map(Vec::as_slice)
                && let (Some(f), Some(a), Some(i)) = (f.as_str(), a.as_str(), i.as_str())
            {
                ix.hidden.push((f.into(), a.into(), i.into()));
            }
        }
        if let Some(m) = v.get("cleared").and_then(Value::as_object) {
            for (f, t) in m.iter().take(FOLDERS_MAX) {
                if let Some(t) = t.as_i64() {
                    ix.cleared.insert(f.clone(), t);
                }
            }
        }
        if let Some(m) = v.get("open").and_then(Value::as_object) {
            for (f, x) in m.iter().take(FOLDERS_MAX) {
                if let Some([a, i]) = x.as_array().map(Vec::as_slice)
                    && let (Some(a), Some(i)) = (a.as_str(), i.as_str())
                    && valid_id(i)
                {
                    ix.open.insert(f.clone(), (a.into(), i.into()));
                }
            }
        }
        if let Some([f, a, i]) = v.get("last").and_then(Value::as_array).map(Vec::as_slice)
            && let (Some(f), Some(a), Some(i)) = (f.as_str(), a.as_str(), i.as_str())
            && valid_id(i)
        {
            ix.last = Some((f.into(), a.into(), i.into()));
        }
        for f in v.get("hiddenProjects").and_then(Value::as_array).into_iter().flatten().take(FOLDERS_MAX) {
            if let Some(f) = f.as_str() {
                ix.hidden_projects.push(f.into());
            }
        }
        ix
    }

    /// Read the index (a missing or damaged file is an empty index).
    pub fn load(path: &Path) -> Index {
        match crate::routines::store::read_private(path) {
            Ok(t) => serde_json::from_str::<Value>(&t).map(|v| Index::from_json(&v)).unwrap_or_default(),
            Err(_) => Index::default(),
        }
    }

    /// Write the index owner-only (through a new file and a rename); creates the folder.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(d) = path.parent() {
            ferrum_platform::private::ensure_private_dir(d)?;
        }
        crate::routines::store::write_private(path, &self.to_json().to_string())
    }

    fn find_mut(&mut self, folder: &str, agent: &str, id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.folder == folder && e.agent == agent && e.id == id)
    }

    /// A chat was used now (`title`: its first user message when it is new).
    pub fn touch(&mut self, folder: &str, agent: &str, id: &str, title: &str, now_ms: i64) {
        self.touch_named(folder, agent, None, id, title, now_ms);
    }

    /// [`Index::touch`], also storing the name the agent has now (`None`: keep what is stored).
    pub fn touch_named(&mut self, folder: &str, agent: &str, agent_name: Option<&str>, id: &str, title: &str, now_ms: i64) {
        if !valid_id(id) {
            return;
        }
        self.hidden.retain(|(f, a, i)| !(f == folder && a == agent && i == id));
        match self.find_mut(folder, agent, id) {
            Some(e) => {
                e.updated_ms = now_ms;
                if let Some(n) = agent_name.and_then(cut_name) {
                    e.agent_name = Some(n);
                }
                if e.title.is_empty() {
                    e.title = one_line(title, TITLE_MAX);
                }
                e.messages = e.messages.map(|n| n.saturating_add(1));
            }
            None => self.entries.push(Entry {
                folder: folder.into(),
                agent: agent.into(),
                agent_name: agent_name.and_then(cut_name),
                id: id.into(),
                title: one_line(title, TITLE_MAX),
                renamed: None,
                created_ms: now_ms,
                updated_ms: now_ms,
                messages: Some(1),
                pinned: false,
            }),
        }
        // a chat used again in a project that was removed from the list brings it back
        self.hidden_projects.retain(|f| f != folder);
        if self.entries.len() > ENTRIES_MAX {
            self.entries.sort_by_key(|e| std::cmp::Reverse(e.updated_ms));
            self.entries.truncate(ENTRIES_MAX);
        }
    }

    /// The chat's own title changed (a terminal agent's window title): the index title and
    /// the time are updated; the user's rename is not touched. A chat with no entry is left.
    pub fn set_title(&mut self, folder: &str, agent: &str, id: &str, title: &str, now_ms: i64) {
        if let Some(e) = self.find_mut(folder, agent, id) {
            e.title = one_line(title, TITLE_MAX);
            e.updated_ms = now_ms;
        }
    }

    /// The distinct agent ids of the folder's chats (`None`: all folders), each with the
    /// newest name stored for it (for the History filter). Names are untrusted: reveal them.
    pub fn agents_in(&self, folder: Option<&str>) -> Vec<(String, Option<String>)> {
        let mut out: Vec<(String, Option<String>, i64)> = Vec::new();
        for e in self.entries.iter().filter(|e| folder.is_none_or(|f| e.folder == f)) {
            match out.iter_mut().find(|o| o.0 == e.agent) {
                Some(o) => {
                    if let Some(n) = &e.agent_name
                        && (o.1.is_none() || e.updated_ms >= o.2)
                    {
                        o.1 = Some(n.clone());
                        o.2 = e.updated_ms;
                    }
                }
                None => out.push((e.agent.clone(), e.agent_name.clone(), e.updated_ms)),
            }
        }
        out.into_iter().map(|(a, n, _)| (a, n)).collect()
    }

    /// The user's own title (`None` / empty: back to the agent's).
    pub fn rename(&mut self, folder: &str, agent: &str, id: &str, title: Option<&str>) {
        let t = title.map(|t| one_line(t, TITLE_MAX)).filter(|t| !t.is_empty());
        match self.find_mut(folder, agent, id) {
            Some(e) => e.renamed = t,
            None if t.is_some() && valid_id(id) => self.entries.push(Entry { folder: folder.into(), agent: agent.into(), id: id.into(), renamed: t, ..Default::default() }),
            None => {}
        }
    }

    /// Remove a chat from the list (Ferrum's index only; the agent's own store keeps it).
    pub fn hide(&mut self, folder: &str, agent: &str, id: &str) {
        self.entries.retain(|e| !(e.folder == folder && e.agent == agent && e.id == id));
        if !self.hidden.iter().any(|(f, a, i)| f == folder && a == agent && i == id) {
            self.hidden.push((folder.into(), agent.into(), id.into()));
        }
        if self.hidden.len() > HIDDEN_MAX {
            let cut = self.hidden.len() - HIDDEN_MAX;
            self.hidden.drain(..cut);
        }
        if self.open.get(folder).is_some_and(|(a, i)| a == agent && i == id) {
            self.open.remove(folder);
        }
        if self.last.as_ref().is_some_and(|(f, a, i)| f == folder && a == agent && i == id) {
            self.last = None;
        }
    }

    /// Pin or unpin a chat (Agent Mode's list). A chat Ferrum has no entry for gets one.
    pub fn pin(&mut self, folder: &str, agent: &str, id: &str, pinned: bool) {
        match self.find_mut(folder, agent, id) {
            Some(e) => e.pinned = pinned,
            None if pinned && valid_id(id) => self.entries.push(Entry { folder: folder.into(), agent: agent.into(), id: id.into(), pinned, ..Default::default() }),
            None => {}
        }
    }

    /// The chat an Agent Mode window shows now (`None`: a new, empty chat).
    pub fn set_last(&mut self, chat: Option<(&str, &str, &str)>) {
        self.last = match chat {
            Some((f, a, i)) if valid_id(i) => Some((f.into(), a.into(), i.into())),
            _ => None,
        };
    }

    /// "Remove from list" of a project (`false`: shown again).
    pub fn hide_project(&mut self, folder: &str, hidden: bool) {
        self.hidden_projects.retain(|f| f != folder);
        if hidden {
            self.hidden_projects.push(folder.into());
        }
    }

    /// Clear the folder's history: nothing active up to now is listed any more.
    pub fn clear(&mut self, folder: &str, now_ms: i64) {
        self.entries.retain(|e| e.folder != folder);
        self.hidden.retain(|(f, _, _)| f != folder);
        self.cleared.insert(folder.into(), now_ms);
        self.open.remove(folder);
        if self.last.as_ref().is_some_and(|(f, _, _)| f == folder) {
            self.last = None;
        }
    }

    pub fn set_open(&mut self, folder: &str, chat: Option<(&str, &str)>) {
        match chat {
            Some((a, i)) if valid_id(i) => {
                self.open.insert(folder.into(), (a.into(), i.into()));
            }
            _ => {
                self.open.remove(folder);
            }
        }
    }

    pub fn is_hidden(&self, folder: &str, s: &Summary) -> bool {
        self.hidden.iter().any(|(f, a, i)| f == folder && *a == s.agent && *i == s.id) || self.cleared.get(folder).is_some_and(|t| s.updated_ms <= *t)
    }

    /// The folder's chats: the agents' listings and Ferrum's own entries merged by (agent,
    /// id), the user's rename first, then the agent's title; hidden / cleared ones left
    /// out; newest first.
    pub fn merge(&self, folder: &str, sources: &[Listing]) -> Vec<Summary> {
        let mut out: Vec<Summary> = Vec::new();
        for l in sources {
            for s in &l.items {
                if !out.iter().any(|o| o.agent == s.agent && o.id == s.id) {
                    out.push(s.clone());
                }
            }
        }
        for e in self.entries.iter().filter(|e| e.folder == folder) {
            match out.iter_mut().find(|o| o.agent == e.agent && o.id == e.id) {
                Some(o) => {
                    if let Some(r) = &e.renamed {
                        o.title = r.clone();
                    }
                    if e.agent_name.is_some() {
                        o.agent_name = e.agent_name.clone();
                    }
                    o.updated_ms = o.updated_ms.max(e.updated_ms);
                    if o.created_ms == 0 {
                        o.created_ms = e.created_ms;
                    }
                }
                None if e.created_ms > 0 || e.updated_ms > 0 => out.push(Summary {
                    agent: e.agent.clone(),
                    agent_name: e.agent_name.clone(),
                    id: e.id.clone(),
                    title: e.renamed.clone().unwrap_or_else(|| e.title.clone()),
                    created_ms: e.created_ms,
                    updated_ms: e.updated_ms,
                    messages: e.messages,
                }),
                None => {}
            }
        }
        out.retain(|s| !self.is_hidden(folder, s));
        out.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then_with(|| a.id.cmp(&b.id)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(agent: &str, id: &str, title: &str, t: i64) -> Summary {
        Summary { agent: agent.into(), agent_name: None, id: id.into(), title: title.into(), created_ms: t, updated_ms: t, messages: None }
    }

    #[test]
    fn merge_rename_hide_clear() {
        let mut ix = Index::default();
        ix.touch("/w", "codex", "t9", "a Ferrum chat", 50);
        ix.touch("/x", "codex", "t8", "another folder", 60);
        let store = Listing { items: vec![sum("claude-code", "a", "store title", 10), sum("claude-code", "b", "B", 30)], notes: vec![] };
        let m = ix.merge("/w", std::slice::from_ref(&store));
        assert_eq!(m.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), vec!["t9", "b", "a"]);
        ix.rename("/w", "claude-code", "a", Some("  Mine  "));
        assert_eq!(ix.merge("/w", std::slice::from_ref(&store)).iter().find(|s| s.id == "a").unwrap().title, "Mine");
        ix.hide("/w", "claude-code", "b");
        assert!(!ix.merge("/w", std::slice::from_ref(&store)).iter().any(|s| s.id == "b"));
        ix.clear("/w", 100);
        assert!(ix.merge("/w", std::slice::from_ref(&store)).is_empty());
        // the other folder is untouched
        assert_eq!(ix.merge("/x", &[]).len(), 1);
        // a chat used after the clear is listed again
        ix.touch("/w", "codex", "t10", "new", 200);
        assert_eq!(ix.merge("/w", &[]).len(), 1);
    }

    #[test]
    fn pinned_last_and_hidden_projects_round_trip() {
        let id = "11111111-1111-4111-8111-111111111111";
        let mut ix = Index::default();
        ix.touch("/w", "claude-code", id, "hello", 5);
        ix.pin("/w", "claude-code", id, true);
        ix.set_last(Some(("/w", "claude-code", id)));
        ix.hide_project("/old", true);
        let back = Index::from_json(&ix.to_json());
        assert_eq!(back, ix);
        assert!(back.entries[0].pinned);
        assert_eq!(back.last, Some(("/w".into(), "claude-code".into(), id.into())));
        assert_eq!(back.hidden_projects, vec!["/old".to_string()]);
        // an index written before these fields loads with their defaults
        let old = Index::from_json(&json!({"entries": [{"folder": "/w", "agent": "a", "id": id, "title": "t"}]}));
        assert!(!old.entries[0].pinned && old.last.is_none() && old.hidden_projects.is_empty());
        // using a chat of a removed project brings it back; hiding the last chat forgets it
        ix.touch("/old", "claude-code", id, "x", 6);
        assert!(ix.hidden_projects.is_empty());
        ix.hide("/w", "claude-code", id);
        assert_eq!(ix.last, None);
        ix.pin("/n", "codex", "bad id with spaces", true);
        assert!(!ix.entries.iter().any(|e| e.folder == "/n"));
    }

    #[test]
    fn saves_owner_only_and_loads() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("state").join("chat-history.json");
        let mut ix = Index::default();
        ix.touch("/w", "claude-code", "11111111-1111-4111-8111-111111111111", "hello", 5);
        ix.set_open("/w", Some(("claude-code", "11111111-1111-4111-8111-111111111111")));
        ix.save(&p).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let back = Index::load(&p);
        assert_eq!(back, ix);
        assert_eq!(Index::load(&d.path().join("missing.json")), Index::default());
    }

    const ID: &str = "11111111-1111-4111-8111-111111111111";

    #[test]
    fn an_entry_keeps_its_agent_name_through_save_and_load() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("chat-history.json");
        let mut ix = Index::default();
        ix.touch_named("/w", "term:abc", Some("Aider"), ID, "hello", 5);
        ix.save(&p).unwrap();
        let back = Index::load(&p);
        assert_eq!(back, ix);
        assert_eq!(back.entries[0].agent_name.as_deref(), Some("Aider"));
        // no name: the key is left out, and the touch of a named chat without a name keeps it
        let mut plain = Index::default();
        plain.touch("/w", "codex", ID, "x", 1);
        assert!(plain.to_json()["entries"][0].get("agentName").is_none());
        ix.touch("/w", "term:abc", ID, "again", 9);
        assert_eq!(ix.entries[0].agent_name.as_deref(), Some("Aider"));
    }

    #[test]
    fn an_old_file_without_the_name_loads() {
        let old = Index::from_json(&json!({"entries": [{"folder": "/w", "agent": "codex", "id": ID, "title": "t", "updated": 3}]}));
        assert_eq!(old.entries.len(), 1);
        assert_eq!(old.entries[0].agent_name, None);
        assert_eq!(old.entries[0].title, "t");
        // a name that is not a string, or empty, is none
        let odd = Index::from_json(&json!({"entries": [{"id": ID, "agentName": 7}, {"id": "b", "agentName": ""}]}));
        assert!(odd.entries.iter().all(|e| e.agent_name.is_none()));
    }

    #[test]
    fn merge_carries_the_name_into_the_summary() {
        let mut ix = Index::default();
        ix.touch_named("/w", "term:abc", Some("Aider"), "t1", "one", 50);
        ix.touch_named("/w", "claude-code", Some("Claude Code"), "a", "two", 20);
        let store = Listing { items: vec![sum("claude-code", "a", "store title", 10)], notes: vec![] };
        let m = ix.merge("/w", std::slice::from_ref(&store));
        assert_eq!(m.iter().find(|s| s.id == "t1").unwrap().agent_name.as_deref(), Some("Aider"));
        assert_eq!(m.iter().find(|s| s.id == "a").unwrap().agent_name.as_deref(), Some("Claude Code"));
    }

    #[test]
    fn set_title_does_not_touch_a_rename() {
        let mut ix = Index::default();
        ix.touch_named("/w", "term:abc", Some("Aider"), "t1", "first", 10);
        ix.rename("/w", "term:abc", "t1", Some("Mine"));
        ix.set_title("/w", "term:abc", "t1", "  vim  README\n", 77);
        let e = &ix.entries[0];
        assert_eq!((e.title.as_str(), e.updated_ms, e.renamed.as_deref()), ("vim README", 77, Some("Mine")));
        assert_eq!(ix.merge("/w", &[])[0].title, "Mine");
        // a chat with no entry gets none
        ix.set_title("/w", "term:abc", "nope", "x", 1);
        assert_eq!(ix.entries.len(), 1);
    }

    #[test]
    fn agents_in_lists_each_agent_once_with_its_newest_name() {
        let mut ix = Index::default();
        ix.touch_named("/w", "term:abc", Some("Old name"), "t1", "a", 10);
        ix.touch_named("/w", "term:abc", Some("New name"), "t2", "b", 30);
        ix.touch_named("/w", "term:abc", None, "t3", "c", 20);
        ix.touch("/w", "codex", "c1", "d", 5);
        ix.touch_named("/x", "term:other", Some("Other"), "t4", "e", 6);
        let mut w = ix.agents_in(Some("/w"));
        w.sort();
        assert_eq!(w, vec![("codex".to_string(), None), ("term:abc".to_string(), Some("New name".to_string()))]);
        assert_eq!(ix.agents_in(None).len(), 3);
        assert!(ix.agents_in(Some("/none")).is_empty());
    }

    #[test]
    fn an_overlong_stored_name_is_cut() {
        let long = "\u{e9}".repeat(100);
        let ix = Index::from_json(&json!({"entries": [{"id": ID, "agentName": long}]}));
        assert_eq!(ix.entries[0].agent_name.as_deref().unwrap().chars().count(), 40);
        let mut ix = Index::default();
        ix.touch_named("/w", "a", Some(&long), ID, "t", 1);
        assert_eq!(ix.entries[0].agent_name.as_deref().unwrap().chars().count(), 40);
    }

    #[test]
    fn a_blank_stored_name_is_no_name() {
        for blank in ["", "   ", "\t\n"] {
            assert_eq!(cut_name(blank), None, "{blank:?}");
            let ix = Index::from_json(&json!({"entries": [{"id": ID, "agentName": blank}]}));
            assert_eq!(ix.entries[0].agent_name, None, "{blank:?}");
            let mut ix = Index::default();
            ix.touch_named("/w", "a", Some(blank), ID, "t", 1);
            assert_eq!(ix.entries[0].agent_name, None, "{blank:?}");
        }
        assert_eq!(cut_name("  Zeta  "), Some("Zeta".to_string()));
        let ix = Index::from_json(&json!({"entries": [{"id": ID, "agentName": "  Zeta  "}]}));
        assert_eq!(ix.entries[0].agent_name.as_deref(), Some("Zeta"));
    }

    #[test]
    fn agent_name_shown_is_revealed() {
        let ix = Index::from_json(&json!({"entries": [{"folder": "/w", "id": ID, "agent": "term:x", "updated": 1, "agentName": "Ai\u{1b}[2Jder\u{202e}gnp"}]}));
        let m = ix.merge("/w", &[]);
        let shown = m[0].agent_name_shown().unwrap();
        assert_eq!(shown, "Ai\\u{001b}[2Jder\\u{202e}gnp");
        assert!(!shown.contains('\u{1b}') && !shown.contains('\u{202e}'));
        assert_eq!(Summary::default().agent_name_shown(), None);
    }
}

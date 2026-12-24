//! `settings.json` (JSONC) handling with VS Code setting names.
//!
//! Precedence: built-in defaults < user settings (`~/.config/ferrum/settings.json`)
//! < workspace settings (`<root>/.vscode/settings.json`). Object-valued
//! settings whose default is an object (e.g. `files.exclude`) are merged across
//! layers, like VS Code does.

use crate::safe_read::ReadPolicy;
use crate::util::write_atomic;
use crate::watcher::{FsEvent, Watcher};
use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// `~/.config/ferrum` (honours `FERRUM_CONFIG_DIR`).
pub fn config_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("FERRUM_CONFIG_DIR") {
        return PathBuf::from(d);
    }
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".config")).join("ferrum")
}

/// Remove comments and trailing commas from JSONC text (string-aware).
pub fn strip_jsonc(src: &str) -> String {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let chars: Vec<char> = src.chars().collect();
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut i = 0;
    let mut in_str = false;
    let mut last_comma: Option<usize> = None;
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 1;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match c {
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i += 2;
            }
            '"' => {
                in_str = true;
                last_comma = None;
                out.push(c);
                i += 1;
            }
            ',' => {
                last_comma = Some(out.len());
                out.push(c);
                i += 1;
            }
            '}' | ']' => {
                if let Some(ci) = last_comma.take() {
                    out[ci] = ' ';
                }
                out.push(c);
                i += 1;
            }
            c if c.is_whitespace() => {
                out.push(c);
                i += 1;
            }
            _ => {
                last_comma = None;
                out.push(c);
                i += 1;
            }
        }
    }
    out.into_iter().collect()
}

pub fn parse_jsonc(src: &str) -> Result<Value> {
    let cleaned = strip_jsonc(src);
    if cleaned.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    Ok(serde_json::from_str(&cleaned)?)
}

/// Built-in defaults (VS Code names and values).
pub fn default_settings() -> Value {
    let mut defaults = json!({
        // Forge: the bundled JetBrains Mono at 13.5 px on 22 px lines.
        "editor.fontSize": 13.5,
        // Git sync (VS Code's `extensions/git/package.json` defaults).
        "git.confirmSync": true,
        "git.rebaseWhenSync": false,
        "git.autofetch": false,
        "git.autofetchPeriod": 180,
        "git.agentWorktrees.sizeReminder": 5,
        "git.showActionButton": { "commit": true, "publish": true, "sync": true },
        "editor.fontFamily": "'JetBrains Mono', monospace",
        "editor.fontWeight": "normal",
        "editor.lineHeight": 1.63,
        "editor.tabSize": 4,
        "editor.insertSpaces": true,
        "editor.detectIndentation": true,
        "editor.wordWrap": "off",
        "editor.wordWrapColumn": 80,
        "editor.wrappingIndent": "same",
        "editor.folding": true,
        "editor.foldingStrategy": "auto",
        "editor.showFoldingControls": "mouseover",
        "editor.foldingHighlight": true,
        "editor.foldingMaximumRegions": 5000,
        "editor.minimap.enabled": true,
        "editor.minimap.side": "right",
        // A quieter minimap: blocks, 80 columns.
        "editor.minimap.renderCharacters": false,
        "editor.minimap.maxColumn": 80,
        "editor.minimap.scale": 1,
        "editor.minimap.showSlider": "mouseover",
        "editor.minimap.size": "proportional",
        "editor.inlayHints.enabled": "on",
        "editor.lineNumbers": "on",
        "editor.renderWhitespace": "selection",
        "editor.cursorBlinking": "blink",
        "editor.cursorStyle": "line",
        "editor.rulers": [],
        "editor.formatOnSave": false,
        "files.autoSave": "off",
        "files.autoSaveDelay": 1000,
        "files.eol": "auto",
        "files.enableTrash": true,
        "files.trimTrailingWhitespace": false,
        "files.insertFinalNewline": false,
        "files.simpleDialog.enable": false,
        "ferrum.dialogs.wslWindowsPicker": true,
        "files.exclude": {
            "**/.git": true, "**/.svn": true, "**/.hg": true,
            "**/.DS_Store": true, "**/Thumbs.db": true
        },
        "search.exclude": {
            "**/node_modules": true, "**/bower_components": true, "**/*.code-search": true
        },
        "search.useIgnoreFiles": true,
        "workbench.colorTheme": "Ferrum Forge",
        // What an empty window shows: "welcomePage" | "none".
        "workbench.startupEditor": "welcomePage",
        // Row and bar heights of the chrome: "compact" | "comfortable" | "spacious".
        "ferrum.density": "comfortable",
        // The title bar's search box (VS Code's command center) and the editor's
        // breadcrumb row.
        "window.commandCenter": true,
        "breadcrumbs.enabled": true,
        "workbench.iconTheme": null,
        "workbench.sideBar.location": "left",
        "explorer.confirmDelete": true,
        "workbench.hover.delay": 500,
        "explorer.confirmDragAndDrop": true,
        "window.zoomLevel": 0,
        // Which renderer draws the window: "auto" | "cpu" | "gpu". User layer only (never read
        // from a folder's settings); takes effect at the next start.
        "ferrum.window.renderer": "auto",
        "terminal.integrated.shell.linux": null,
        "terminal.integrated.fontSize": 13.5,
        "terminal.integrated.defaultProfile.linux": null,
        // Defaults of settings read elsewhere with these same fallbacks, listed so the
        // Settings editor (settings_schema.rs) can show them.
        "workbench.layoutControl.enabled": true,
        "editor.smoothScrolling": true,
        "editor.guides.indentation": true,
        "editor.quickSuggestions": true,
        "ferrum.journal.enabled": true,
        "terminal.integrated.fontFamily": "",
        "terminal.integrated.scrollback": 1000,
        "terminal.integrated.cursorStyle": "block",
        "terminal.integrated.cursorBlinking": false,
        "terminal.integrated.copyOnSelection": false,
        "ferrum.terminal.ctrlCopyPaste": "auto",
        // User layer only (read by `agent::settings` and `collab::setting`, which never
        // look at these defaults).
        "ferrum.agent.enabled": true,
        "ferrum.agent.follow": "off",
        "ferrum.agent.claude.defaultMode": "ask",
        "ferrum.agent.codex.defaultMode": "ask",
        "ferrum.agent.claude.allowPersistentRules": false,
        "ferrum.agent.handoff.confirm": true,
        // How Ferrum starts, user layer only: "ask" | "ide" | "agent".
        "ferrum.startupMode": "ask",
        // Where chats without a project run, user layer only:
        // "auto" | "local" | a remote authority ("wsl+Ubuntu").
        "ferrum.agentMode.scratchHost": "auto",
        "ferrum.collab.userName": "",
        // Where components are downloaded from (user layer only): "" is the official release.
        "ferrum.components.source": ""
    });
    // The built-in feature switches (user layer only; `ferrum::features` reads them). Added
    // here because the `json!` above is at the macro recursion limit.
    if let Value::Object(m) = &mut defaults {
        // user layer only; the same default as `ferrum::vault::propose::PROPOSE_DEFAULT`
        m.insert("ferrum.vault.agentsProposeKeys".to_string(), Value::Bool(true));
        // user layer only (read by `agent::settings`): the vendor logos of the agent marks
        m.insert("ferrum.agent.vendorLogos".to_string(), Value::Bool(true));
        // user layer only (read by `agent::settings`): the agents' tool that opens a file in Ferrum
        m.insert("ferrum.agent.openFileTool".to_string(), Value::Bool(true));
        // user layer only (read by `agent::settings`): Claude Code's suggested next message
        m.insert("ferrum.agent.claude.promptSuggestions".to_string(), Value::Bool(true));
        for key in ["agents", "terminalAgents", "collaboration", "vault", "remote", "languageServers"] {
            m.insert(format!("ferrum.features.{key}"), Value::Bool(true));
        }
    }
    defaults
}

// ---- key paths: nested objects and dotted keys are the same thing -----------------
//
// `"a.b.c": 1`, `{"a": {"b": {"c": 1}}}` and `{"a.b": {"c": 1}}` all set the key path
// `a.b.c`. Every consumer (lookup, the trust restriction, the language-server
// configuration answer) goes through the functions below, so none of them can be bypassed
// by choosing a different spelling of the same path.

/// Every dotted prefix of `path`, shortest first (`a`, `a.b`, `a.b.c`).
fn dotted_prefixes(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('.').map(move |(i, _)| &path[..i]).chain(std::iter::once(path))
}

/// Is the fully flattened key path `path` restricted by `pred`? True when `pred` holds for
/// the path or any dotted prefix of it (so `a.path.b` is restricted when `a.path` is).
pub fn path_restricted(pred: fn(&str) -> bool, path: &str) -> bool {
    dotted_prefixes(path).any(pred)
}

fn join_path(prefix: &str, k: &str) -> String {
    if prefix.is_empty() { k.to_string() } else { format!("{prefix}.{k}") }
}

/// A copy of the layer `map` without every member whose fully flattened path is
/// restricted — at any depth, inside objects and inside objects in arrays.
pub fn restrict_layer(map: &Map<String, Value>, pred: fn(&str) -> bool) -> Map<String, Value> {
    restrict_map(map, "", pred)
}

fn restrict_map(map: &Map<String, Value>, prefix: &str, pred: fn(&str) -> bool) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in map {
        let full = join_path(prefix, k);
        if path_restricted(pred, &full) {
            continue;
        }
        out.insert(k.clone(), restrict_value(v, &full, pred));
    }
    out
}

fn restrict_value(v: &Value, path: &str, pred: fn(&str) -> bool) -> Value {
    match v {
        Value::Object(m) => Value::Object(restrict_map(m, path, pred)),
        Value::Array(a) => Value::Array(a.iter().map(|x| restrict_value(x, path, pred)).collect()),
        other => other.clone(),
    }
}

/// Every leaf of `map` with its fully flattened key path (objects are descended into;
/// arrays and scalars are leaves). For auditing what a layer sets.
pub fn flatten_layer(map: &Map<String, Value>) -> Vec<(String, Value)> {
    fn walk(prefix: &str, v: &Value, out: &mut Vec<(String, Value)>) {
        match v {
            Value::Object(m) if !m.is_empty() => {
                for (k, x) in m {
                    walk(&join_path(prefix, k), x, out);
                }
            }
            other => out.push((prefix.to_string(), other.clone())),
        }
    }
    let mut out = Vec::new();
    for (k, v) in map {
        walk(k, v, &mut out);
    }
    out
}

/// Deep merge: objects merge member-wise (recursively), anything else replaces.
fn merge_into(dst: &mut Value, src: Value) {
    match (dst, src) {
        (Value::Object(d), Value::Object(s)) => {
            for (k, v) in s {
                match d.get_mut(&k) {
                    Some(slot) => merge_into(slot, v),
                    None => {
                        d.insert(k, v);
                    }
                }
            }
        }
        (dst, src) => *dst = src,
    }
}

/// Nest a value under the dotted path `rest` (`"a.b"`, v) -> `{"a": {"b": v}}`.
fn nest(rest: &str, v: Value) -> Value {
    rest.rsplit('.').fold(v, |acc, seg| {
        let mut m = Map::new();
        m.insert(seg.to_string(), acc);
        Value::Object(m)
    })
}

/// The value of the key path `key` in one layer, whichever spelling it was written in
/// (flat, nested, or mixed; members are merged in file order). Members below `key`
/// written flat (`"key.x.y": 1`) are nested (`{"x": {"y": 1}}`).
pub fn lookup(map: &Map<String, Value>, key: &str) -> Option<Value> {
    let mut acc: Option<Value> = None;
    let mut add = |v: Value| match acc.as_mut() {
        Some(a) => merge_into(a, v),
        None => acc = Some(v),
    };
    for (k, v) in map {
        if k == key {
            add(v.clone());
        } else if let Some(rest) = key.strip_prefix(k.as_str()).and_then(|r| r.strip_prefix('.')) {
            if let Value::Object(m) = v
                && let Some(x) = lookup(m, rest)
            {
                add(x);
            }
        } else if let Some(rest) = k.strip_prefix(key).and_then(|r| r.strip_prefix('.')) {
            add(nest(rest, v.clone()));
        }
    }
    acc
}

/// One layer as a nested tree: every dotted top-level key is split into nested objects
/// and merged (`{"a.b": 1, "a": {"c": 2}}` -> `{"a": {"b": 1, "c": 2}}`). Keys inside
/// values are kept as written (glob keys of `files.exclude` contain dots).
pub fn layer_tree(map: &Map<String, Value>) -> Value {
    let mut tree = Value::Object(Map::new());
    for (k, v) in map {
        merge_into(&mut tree, nest(k, v.clone()));
    }
    tree
}

type Sig = Option<(SystemTime, u64)>;

fn sig_of(p: &Path) -> Sig {
    std::fs::metadata(p).ok().map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()))
}

pub struct Settings {
    user_path: PathBuf,
    workspace_path: Option<PathBuf>,
    user: Map<String, Value>,
    /// The workspace layer as read.
    workspace: Map<String, Value>,
    /// The workspace layer every accessor sees: `workspace` minus every restricted key path
    /// while a restriction is set ([`restrict_layer`]); recomputed on every (re)load and
    /// restriction change.
    workspace_eff: Map<String, Value>,
    defaults: Map<String, Value>,
    sigs: [Sig; 2],
    /// Per-layer (user, workspace) parse/IO error of the last (re)load. A layer
    /// with an error is never written to.
    layer_err: [Option<String>; 2],
    /// Workspace-trust restriction: keys for which the workspace layer is ignored.
    restricted: Option<fn(&str) -> bool>,
    /// Parse/IO error from the last (re)load, if any (previous values are kept).
    pub last_error: Option<String>,
    /// The workspace layer was supplied by the caller ([`Settings::set_workspace_layer_external`])
    /// instead of read from a local file.
    external_workspace: bool,
}

/// Read one layer through `safe_read` (regular file, size cap, symlink policy: the user
/// layer follows symlinks, the workspace layer only to files inside the workspace).
fn read_layer(path: &Path, policy: &ReadPolicy) -> Result<Option<Map<String, Value>>> {
    match crate::safe_read::read_optional(path, policy) {
        Ok(Some(text)) => match parse_jsonc(&text).with_context(|| format!("parsing {}", path.display()))? {
            Value::Object(m) => Ok(Some(m)),
            _ => anyhow::bail!("{} must contain a JSON object", path.display()),
        },
        Ok(None) => Ok(Some(Map::new())),
        Err(e) => Err(anyhow::anyhow!("reading {}: {e}", path.display())),
    }
}

/// Policy for the workspace layer `<root>/.vscode/settings.json`.
fn workspace_policy(wp: &Path) -> ReadPolicy {
    let root = wp.parent().and_then(Path::parent).unwrap_or(wp);
    ReadPolicy::workspace(root)
}

impl Settings {
    /// Load from explicit paths (`workspace_root` adds `.vscode/settings.json`).
    pub fn load(user_path: PathBuf, workspace_root: Option<&Path>) -> Settings {
        let defaults = match default_settings() {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let mut s = Settings {
            user_path,
            workspace_path: workspace_root.map(|r| r.join(".vscode").join("settings.json")),
            user: Map::new(),
            workspace: Map::new(),
            workspace_eff: Map::new(),
            defaults,
            sigs: [None, None],
            layer_err: [None, None],
            restricted: None,
            last_error: None,
            external_workspace: false,
        };
        s.reload();
        s
    }

    /// Use `map` as the workspace layer (a remote workspace: the server read its
    /// `.vscode/settings.json`). Only for settings loaded without a local workspace root;
    /// the trust restriction applies to it exactly as to a file layer, and reloads keep it.
    pub fn set_workspace_layer_external(&mut self, map: Map<String, Value>) {
        debug_assert!(self.workspace_path.is_none(), "external workspace layer on settings with a local workspace file");
        self.workspace = map;
        self.external_workspace = true;
        self.recompute_workspace();
    }

    /// The externally supplied workspace layer as given (before the restriction), if any.
    pub fn workspace_layer_external(&self) -> Option<&Map<String, Value>> {
        self.external_workspace.then_some(&self.workspace)
    }

    /// Load from `~/.config/ferrum/settings.json`.
    pub fn load_default(workspace_root: Option<&Path>) -> Settings {
        Self::load(config_dir().join("settings.json"), workspace_root)
    }

    pub fn user_path(&self) -> &Path {
        &self.user_path
    }
    pub fn workspace_path(&self) -> Option<&Path> {
        self.workspace_path.as_deref()
    }

    fn reload(&mut self) {
        self.last_error = None;
        self.layer_err = [None, None];
        match read_layer(&self.user_path, &ReadPolicy::config()) {
            Ok(Some(m)) => self.user = m,
            Ok(None) => {}
            Err(e) => self.layer_err[0] = Some(format!("{e:#}")),
        }
        if let Some(wp) = &self.workspace_path {
            match read_layer(wp, &workspace_policy(wp)) {
                Ok(Some(m)) => self.workspace = m,
                Ok(None) => {}
                Err(e) => self.layer_err[1] = Some(format!("{e:#}")),
            }
        }
        self.last_error = self.layer_err[1].clone().or_else(|| self.layer_err[0].clone());
        self.sigs = self.current_sigs();
        self.recompute_workspace();
        if let Some(e) = &self.last_error {
            log::warn!("settings: {e}");
        }
    }

    fn current_sigs(&self) -> [Sig; 2] {
        [sig_of(&self.user_path), self.workspace_path.as_deref().and_then(sig_of)]
    }

    /// Re-read both layers from disk now (e.g. after a workspace-trust change).
    pub fn reload_from_disk(&mut self) {
        self.reload();
    }

    /// Re-read files if their mtime/size changed. Returns true if reloaded.
    pub fn reload_if_changed(&mut self) -> bool {
        if self.current_sigs() == self.sigs {
            return false;
        }
        self.reload();
        true
    }

    /// Returns true if one of the settings files changed and was reloaded.
    pub fn handle_fs_events(&mut self, events: &[FsEvent]) -> bool {
        let hit = events
            .iter()
            .any(|e| e.path == self.user_path || self.workspace_path.as_deref() == Some(e.path.as_path()));
        hit && self.reload_if_changed()
    }

    /// Register both settings files with a watcher.
    pub fn watch(&self, w: &Watcher) {
        w.watch_file(&self.user_path);
        if let Some(p) = &self.workspace_path {
            w.watch_file(p);
        }
    }

    /// Workspace trust: while `Some(pred)`, workspace values of every key for which
    /// `pred(key)` is true are ignored by every accessor (the user layer and defaults
    /// apply). `None` (the default) honours the workspace layer for all keys.
    /// The predicate is applied to fully flattened key paths and their dotted prefixes
    /// ([`path_restricted`]), at any nesting depth ([`restrict_layer`]).
    pub fn set_workspace_restriction(&mut self, pred: Option<fn(&str) -> bool>) {
        self.restricted = pred;
        self.recompute_workspace();
    }

    fn recompute_workspace(&mut self) {
        self.workspace_eff = match self.restricted {
            Some(pred) => restrict_layer(&self.workspace, pred),
            None => self.workspace.clone(),
        };
    }

    /// Whether the workspace layer is currently ignored for the key path `key` (or a
    /// dotted prefix of it).
    pub fn is_workspace_restricted(&self, key: &str) -> bool {
        self.restricted.is_some_and(|f| path_restricted(f, key))
    }

    fn workspace_get(&self, key: &str) -> Option<Value> {
        if self.is_workspace_restricted(key) {
            return None;
        }
        lookup(&self.workspace_eff, key)
    }

    /// The user layer as read.
    pub fn user_layer(&self) -> &Map<String, Value> {
        &self.user
    }

    /// The workspace layer as every accessor sees it (restricted key paths removed while a
    /// restriction is set).
    pub fn workspace_layer(&self) -> &Map<String, Value> {
        &self.workspace_eff
    }

    /// Top-level keys of the user file overlaid with the (restriction-filtered) workspace
    /// file, as written (`"a.b": 1` stays flat; nested objects stay nested).
    pub fn raw_layers(&self) -> Map<String, Value> {
        let mut m = self.user.clone();
        for (k, v) in &self.workspace_eff {
            m.insert(k.clone(), v.clone());
        }
        m
    }

    /// Effective value (workspace > user > default); `Value::Null` if unknown. Each layer
    /// is looked up by key path ([`lookup`]: flat and nested spellings are the same key).
    pub fn value(&self, key: &str) -> Value {
        let def = self.defaults.get(key).cloned();
        let layers = [def.clone(), lookup(&self.user, key), self.workspace_get(key)];
        if def.as_ref().is_some_and(Value::is_object) {
            let mut merged = Map::new();
            for l in layers.into_iter().flatten() {
                if let Value::Object(m) = l {
                    for (k, v) in m {
                        merged.insert(k, v);
                    }
                }
            }
            return Value::Object(merged);
        }
        layers.into_iter().rev().flatten().next().unwrap_or(Value::Null)
    }

    /// Typed lookup; a value of the wrong type in a user/workspace file falls
    /// back to the built-in default.
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        serde_json::from_value(self.value(key))
            .ok()
            .or_else(|| self.defaults.get(key).and_then(|d| serde_json::from_value(d.clone()).ok()))
    }

    pub fn get_bool(&self, key: &str) -> bool {
        self.get(key).unwrap_or(false)
    }
    pub fn get_f64(&self, key: &str) -> f64 {
        self.get(key).unwrap_or(0.0)
    }
    pub fn get_i64(&self, key: &str) -> i64 {
        self.get(key).unwrap_or(0)
    }
    pub fn get_string(&self, key: &str) -> String {
        self.get(key).unwrap_or_default()
    }

    pub fn font_size(&self) -> f64 {
        self.get_f64("editor.fontSize").clamp(6.0, 100.0)
    }
    pub fn font_family(&self) -> String {
        self.get_string("editor.fontFamily")
    }
    pub fn tab_size(&self) -> u32 {
        self.get::<u32>("editor.tabSize").unwrap_or(4).clamp(1, 16)
    }
    pub fn insert_spaces(&self) -> bool {
        self.get_bool("editor.insertSpaces")
    }
    /// `off`, `on`, `wordWrapColumn` or `bounded`.
    pub fn word_wrap(&self) -> String {
        self.get_string("editor.wordWrap")
    }
    pub fn minimap_enabled(&self) -> bool {
        self.get_bool("editor.minimap.enabled")
    }
    /// `off`, `afterDelay`, `onFocusChange` or `onWindowChange`.
    pub fn auto_save(&self) -> String {
        self.get_string("files.autoSave")
    }
    /// Enabled `files.exclude` globs.
    pub fn files_exclude(&self) -> Vec<String> {
        let mut v: Vec<String> = match self.value("files.exclude") {
            Value::Object(m) => m.into_iter().filter(|(_, v)| v.as_bool() == Some(true)).map(|(k, _)| k).collect(),
            _ => vec![],
        };
        v.sort();
        v
    }
    pub fn search_exclude(&self) -> Vec<String> {
        let mut v: Vec<String> = match self.value("search.exclude") {
            Value::Object(m) => m.into_iter().filter(|(_, v)| v.as_bool() == Some(true)).map(|(k, _)| k).collect(),
            _ => vec![],
        };
        v.sort();
        v
    }
    pub fn color_theme(&self) -> String {
        self.get_string("workbench.colorTheme")
    }
    /// `ferrum.window.renderer` as the user's own settings file says it (`None`: not set or not a
    /// string). The user layer only, trusted folder or not: a folder's settings must not make
    /// Ferrum load a graphics driver. Validation (`auto` / `cpu` / `gpu`) is the caller's.
    pub fn renderer_setting(&self) -> Option<String> {
        lookup(&self.user, "ferrum.window.renderer").and_then(|v| v.as_str().map(str::to_string))
    }

    pub fn terminal_shell(&self) -> Option<String> {
        self.get::<Option<String>>("terminal.integrated.shell.linux").flatten()
    }

    /// Set a user setting and write `settings.json`.
    ///
    /// The file is re-read first. If it currently has a parse error the write
    /// is refused with an `Err` (the file is never overwritten while it cannot
    /// be understood). The edit is made in place: only the value of an existing
    /// top-level key is replaced, or a new member is inserted before the closing
    /// brace, so comments and formatting survive. Only if that is impossible and
    /// the file has no comments is it rewritten as pretty JSON (after saving a
    /// `settings.json.bak` copy).
    pub fn set_user(&mut self, key: &str, value: Value) -> Result<()> {
        self.set_layer(false, key, value)
    }

    /// Same for the workspace file; errors if there is no workspace.
    pub fn set_workspace(&mut self, key: &str, value: Value) -> Result<()> {
        anyhow::ensure!(self.workspace_path.is_some(), "no workspace folder");
        self.set_layer(true, key, value)
    }

    fn set_layer(&mut self, workspace: bool, key: &str, value: Value) -> Result<()> {
        self.write_layer(workspace, key, Some(value))
    }

    /// Reset a user setting (the Settings editor's Reset Setting): remove `key` from
    /// `settings.json`, in place, so comments and formatting survive. Every spelling of the
    /// key path goes (`"a.b": 1` and `{"a": {"b": 1}}`); when that cannot be done by cutting
    /// out a top-level member, the file is rewritten as pretty JSON after a `.bak` copy,
    /// never when it has comments. Nothing is written when the key is not there.
    pub fn remove_user(&mut self, key: &str) -> Result<()> {
        self.write_layer(false, key, None)
    }

    /// Same for the workspace file; errors if there is no workspace.
    pub fn remove_workspace(&mut self, key: &str) -> Result<()> {
        anyhow::ensure!(self.workspace_path.is_some(), "no workspace folder");
        self.write_layer(true, key, None)
    }

    /// The workspace layer as read, before the trust restriction (what the file says: the
    /// Settings editor's Workspace scope shows it, marked when Restricted Mode ignores it).
    pub fn workspace_layer_raw(&self) -> &Map<String, Value> {
        &self.workspace
    }

    /// Set (`Some`) or remove (`None`) `key` in one layer's file.
    fn write_layer(&mut self, workspace: bool, key: &str, value: Option<Value>) -> Result<()> {
        // Never mutate a stale in-memory copy: pick up external edits first.
        self.reload();
        let idx = usize::from(workspace);
        let path = if workspace {
            self.workspace_path.clone().context("no workspace")?
        } else {
            self.user_path.clone()
        };
        let verb = if value.is_some() { "saving" } else { "resetting" };
        if let Some(e) = &self.layer_err[idx] {
            anyhow::bail!(
                "not {verb} setting {key:?}: {} has errors and would be overwritten; fix the file first ({e})",
                path.display()
            );
        }
        let mut new_map = if workspace { self.workspace.clone() } else { self.user.clone() };
        match &value {
            Some(v) => {
                new_map.insert(key.to_string(), v.clone());
            }
            None => {
                if !remove_path(&mut new_map, key) {
                    return Ok(());
                }
            }
        }
        let policy = if workspace { workspace_policy(&path) } else { ReadPolicy::config() };
        let existing = crate::safe_read::read_optional(&path, &policy).map_err(|e| anyhow::anyhow!("reading {}: {e}", path.display()))?;
        let expected = Value::Object(new_map.clone());
        let edited = existing
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .and_then(|t| match &value {
                Some(v) => edit_jsonc_key(t, key, v),
                None => remove_jsonc_key(t, key),
            })
            // Safety net: the edited text must parse to exactly the expected map.
            .filter(|t| parse_jsonc(t).ok().as_ref() == Some(&expected));
        let text = match (edited, &existing) {
            (Some(t), _) => t,
            (None, Some(old)) if !old.trim().is_empty() => {
                if has_comments(old) {
                    anyhow::bail!(
                        "not {verb} setting {key:?}: could not edit {} in place and a rewrite would drop its comments",
                        path.display()
                    );
                }
                let mut bak = path.clone().into_os_string();
                bak.push(".bak");
                write_atomic(Path::new(&bak), old.as_bytes())
                    .with_context(|| "writing settings backup".to_string())?;
                serde_json::to_string_pretty(&expected)? + "\n"
            }
            _ => serde_json::to_string_pretty(&expected)? + "\n",
        };
        write_atomic(&path, text.as_bytes())?;
        if workspace {
            self.workspace = new_map;
        } else {
            self.user = new_map;
        }
        self.sigs = self.current_sigs();
        self.recompute_workspace();
        Ok(())
    }
}

/// Remove every spelling of the key path `key` from `map` (a flat member, and the member
/// inside any object whose key is a dotted prefix of it). True if something was removed.
fn remove_path(map: &mut Map<String, Value>, key: &str) -> bool {
    let mut removed = map.remove(key).is_some();
    let prefixes: Vec<String> = map.keys().filter(|k| key.len() > k.len() && key.starts_with(k.as_str()) && key.as_bytes()[k.len()] == b'.').cloned().collect();
    for k in prefixes {
        if let Some(Value::Object(inner)) = map.get_mut(&k) {
            removed |= remove_path(inner, &key[k.len() + 1..]);
        }
    }
    removed
}

// ---- minimal JSONC-preserving editing --------------------------------------------

fn skip_ws_comments(b: &[u8], mut i: usize) -> usize {
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b.get(i) == Some(&b'/') && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b.get(i) == Some(&b'/') && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i = (i + 2).min(b.len());
        } else {
            return i;
        }
    }
}

/// `i` points at the opening quote; returns the index after the closing quote.
fn scan_string(b: &[u8], mut i: usize) -> Option<usize> {
    i += 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// Returns the end index of the JSON value starting at `i`.
fn scan_value(b: &[u8], mut i: usize) -> Option<usize> {
    match *b.get(i)? {
        b'"' => scan_string(b, i),
        b'{' | b'[' => {
            let mut depth = 0usize;
            while i < b.len() {
                match b[i] {
                    b'"' => {
                        i = scan_string(b, i)?;
                        continue;
                    }
                    b'/' if matches!(b.get(i + 1), Some(b'/') | Some(b'*')) => {
                        i = skip_ws_comments(b, i);
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(i + 1);
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            None
        }
        _ => {
            let s = i;
            while i < b.len() && !matches!(b[i], b',' | b'}' | b']' | b'/') && !b[i].is_ascii_whitespace() {
                i += 1;
            }
            (i > s).then_some(i)
        }
    }
}

/// True if `src` contains a `//` or `/* */` comment outside of strings.
fn has_comments(src: &str) -> bool {
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'"' => match scan_string(b, i) {
                Some(e) => {
                    i = e;
                    continue;
                }
                None => return false,
            },
            b'/' if matches!(b.get(i + 1), Some(b'/') | Some(b'*')) => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

struct Member {
    key: String,
    key_start: usize,
    val_start: usize,
    val_end: usize,
}

/// Edit the top-level object of `text` so that `key` has `value`, touching
/// nothing else (comments, ordering, indentation and trailing commas stay).
/// Returns `None` if the text is not shaped as expected.
fn edit_jsonc_key(text: &str, key: &str, value: &Value) -> Option<String> {
    let b = text.as_bytes();
    let bom = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let open = skip_ws_comments(b, bom);
    if b.get(open) != Some(&b'{') {
        return None;
    }
    let mut i = open + 1;
    let mut members: Vec<Member> = Vec::new();
    let mut trailing_comma = false;
    let close;
    loop {
        i = skip_ws_comments(b, i);
        match *b.get(i)? {
            b'}' => {
                close = i;
                break;
            }
            b',' => {
                trailing_comma = true;
                i += 1;
            }
            b'"' => {
                let ke = scan_string(b, i)?;
                let k: String = serde_json::from_str(&text[i..ke]).ok()?;
                let mut j = skip_ws_comments(b, ke);
                if b.get(j) != Some(&b':') {
                    return None;
                }
                j = skip_ws_comments(b, j + 1);
                let ve = scan_value(b, j)?;
                members.push(Member { key: k, key_start: i, val_start: j, val_end: ve });
                trailing_comma = false;
                i = ve;
            }
            _ => return None,
        }
    }
    let crlf = text.contains("\r\n");
    let nl = if crlf { "\r\n" } else { "\n" };
    // Indentation: that of the first member when it starts its own line.
    let indent = members
        .first()
        .and_then(|m| {
            let line_start = text[..m.key_start].rfind('\n').map(|p| p + 1)?;
            let ws = &text[line_start..m.key_start];
            ws.chars().all(|c| c == ' ' || c == '\t').then(|| ws.to_string())
        })
        .unwrap_or_else(|| "  ".to_string());
    let render = |ind: &str| -> Option<String> {
        let v = if value.is_object() || value.is_array() {
            serde_json::to_string_pretty(value).ok()?.replace('\n', &format!("{nl}{ind}"))
        } else {
            serde_json::to_string(value).ok()?
        };
        Some(v)
    };
    if let Some(m) = members.iter().rev().find(|m| m.key == key) {
        // Indent of the line holding the key, for multi-line values.
        let line_start = text[..m.key_start].rfind('\n').map(|p| p + 1).unwrap_or(0);
        let ws: String = text[line_start..m.key_start].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        let v = render(&ws)?;
        return Some(format!("{}{}{}", &text[..m.val_start], v, &text[m.val_end..]));
    }
    let entry = format!("{}: {}", serde_json::to_string(key).ok()?, render(&indent)?);
    // Insertion point: end of the last non-whitespace text before `}` (this
    // keeps a trailing comment on the previous member's line attached to it).
    let mut p = close;
    while p > open + 1 && b[p - 1].is_ascii_whitespace() {
        p -= 1;
    }
    let mut out = String::with_capacity(text.len() + entry.len() + 8);
    match members.last() {
        None => {
            out.push_str(&text[..open + 1]);
            out.push_str(&format!("{nl}{indent}{entry}{nl}"));
            out.push_str(&text[close..]);
        }
        Some(last) => {
            let comma_after_last = !trailing_comma;
            out.push_str(&text[..last.val_end]);
            if comma_after_last {
                out.push(',');
            }
            out.push_str(&text[last.val_end..p]);
            out.push_str(&format!("{nl}{indent}{entry}"));
            if trailing_comma {
                out.push(',');
            }
            out.push_str(&text[p..]);
        }
    }
    Some(out)
}

/// Remove the top-level member `key` from `text`, touching nothing else: its line goes
/// when it had one of its own (with a comment at the end of that line), comments elsewhere
/// stay; when it was the last member, the comma before it goes (a trailing comma after it
/// goes with it). Returns `None` if the text is not shaped as expected or has no such
/// member.
fn remove_jsonc_key(text: &str, key: &str) -> Option<String> {
    let b = text.as_bytes();
    let bom = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let open = skip_ws_comments(b, bom);
    if b.get(open) != Some(&b'{') {
        return None;
    }
    let mut i = open + 1;
    let mut members: Vec<Member> = Vec::new();
    loop {
        i = skip_ws_comments(b, i);
        match *b.get(i)? {
            b'}' => break,
            b',' => i += 1,
            b'"' => {
                let ke = scan_string(b, i)?;
                let k: String = serde_json::from_str(&text[i..ke]).ok()?;
                let mut j = skip_ws_comments(b, ke);
                if b.get(j) != Some(&b':') {
                    return None;
                }
                j = skip_ws_comments(b, j + 1);
                let ve = scan_value(b, j)?;
                members.push(Member { key: k, key_start: i, val_start: j, val_end: ve });
                i = ve;
            }
            _ => return None,
        }
    }
    let idx = members.iter().rposition(|m| m.key == key)?;
    let m = &members[idx];
    let is_last = idx + 1 == members.len();
    // End of the cut: the member, its comma, and the rest of its line when that is only
    // whitespace and a line comment.
    let mut end = m.val_end;
    let mut j = end;
    while j < b.len() && (b[j] == b' ' || b[j] == b'\t') {
        j += 1;
    }
    let had_comma = b.get(j) == Some(&b',');
    if had_comma {
        end = j + 1;
    }
    let mut k = end;
    while k < b.len() && (b[k] == b' ' || b[k] == b'\t') {
        k += 1;
    }
    if b.get(k) == Some(&b'/') && b.get(k + 1) == Some(&b'/') {
        while k < b.len() && b[k] != b'\n' && b[k] != b'\r' {
            k += 1;
        }
    }
    let line_start = text[..m.key_start].rfind('\n').map(|p| p + 1).unwrap_or(0);
    let own_line_start = text[line_start..m.key_start].chars().all(|c| c == ' ' || c == '\t');
    let rest_is_eol = matches!(b.get(k), Some(b'\n') | Some(b'\r'));
    let mut start = m.key_start;
    if own_line_start && rest_is_eol {
        start = line_start;
        end = k;
        if b.get(end) == Some(&b'\r') {
            end += 1;
        }
        if b.get(end) == Some(&b'\n') {
            end += 1;
        }
    }
    let mut out = String::with_capacity(text.len());
    if is_last && !had_comma && idx > 0 {
        // The comma after the previous member goes.
        let prev = &members[idx - 1];
        let c = skip_ws_comments(b, prev.val_end);
        if b.get(c) != Some(&b',') {
            return None;
        }
        out.push_str(&text[..c]);
        out.push_str(&text[c + 1..start]);
    } else {
        out.push_str(&text[..start]);
    }
    out.push_str(&text[end..]);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use std::fs;

    #[test]
    fn jsonc_parsing() {
        let v = parse_jsonc(
            "\u{feff}// top\n{\n /* block */ \"a\": 1, // tail\n \"url\": \"http://x//y,}\",\n \"arr\": [1, 2,],\n \"o\": {\"k\": true,},\n}\n",
        )
        .unwrap();
        assert_eq!(v["a"], 1);
        assert_eq!(v["url"], "http://x//y,}");
        assert_eq!(v["arr"], json!([1, 2]));
        assert_eq!(v["o"]["k"], true);
        assert_eq!(parse_jsonc("  // only comment\n").unwrap(), json!({}));
        assert!(parse_jsonc("{ broken").is_err());
    }

    /// The Forge defaults.
    #[test]
    fn the_agent_worktrees_size_limit_defaults_to_15_gb() {
        assert_eq!(default_settings()["git.agentWorktrees.sizeReminder"], 5);
    }

    #[test]
    fn forge_defaults() {
        let d = default_settings();
        assert_eq!(d["workbench.colorTheme"], "Ferrum Forge");
        assert_eq!(d["editor.fontFamily"], "'JetBrains Mono', monospace");
        assert_eq!(d["editor.fontSize"], 13.5);
        assert_eq!(d["editor.lineHeight"], 1.63);
        assert_eq!(d["terminal.integrated.fontSize"], 13.5);
        assert_eq!(d["editor.minimap.renderCharacters"], false);
        assert_eq!(d["editor.minimap.maxColumn"], 80);
        assert_eq!(d["editor.minimap.enabled"], true);
        assert_eq!(d["ferrum.density"], "comfortable");
        let dir = tempfile::tempdir().unwrap();
        let s = Settings::load(dir.path().join("settings.json"), None);
        assert_eq!(s.font_size(), 13.5);
    }

    #[test]
    fn defaults_and_precedence() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("cfg/settings.json");
        let ws = d.path().join("proj");
        fs::create_dir_all(ws.join(".vscode")).unwrap();
        fs::create_dir_all(user.parent().unwrap()).unwrap();
        fs::write(
            &user,
            r#"{ // user
              "editor.fontSize": 18, "editor.tabSize": 2,
              "files.exclude": {"**/target": true, "**/.git": false,},
              "editor.insertSpaces": "not a bool",
            }"#,
        )
        .unwrap();
        fs::write(ws.join(".vscode/settings.json"), r#"{"editor.tabSize": 8, "files.autoSave": "afterDelay"}"#).unwrap();
        let s = Settings::load(user.clone(), Some(&ws));
        assert!(s.last_error.is_none());
        assert_eq!(s.font_size(), 18.0);
        assert_eq!(s.tab_size(), 8); // workspace wins
        assert!(s.insert_spaces()); // bad type -> default
        assert_eq!(s.auto_save(), "afterDelay");
        assert_eq!(s.word_wrap(), "off");
        assert!(s.minimap_enabled());
        assert_eq!(s.color_theme(), "Ferrum Forge");
        assert_eq!(s.terminal_shell(), None);
        let ex = s.files_exclude();
        assert!(ex.contains(&"**/target".to_string()) && !ex.contains(&"**/.git".to_string()));
        assert!(ex.contains(&"**/.svn".to_string()));
        assert_eq!(s.get::<String>("unknown.key"), None);

        // the key of the older terminal agents, still in a user's file: no notice, no error
        std::fs::write(d.path().join("old.json"), r#"{"ferrum.agent.terminalAgents": [{"id": "x", "name": "X", "command": "y"}], "editor.tabSize": 3}"#).unwrap();
        let s = Settings::load(d.path().join("old.json"), None);
        assert!(s.last_error.is_none(), "{:?}", s.last_error);
        assert_eq!(s.tab_size(), 3);

        // Missing files -> pure defaults.
        let s = Settings::load(d.path().join("none.json"), None);
        assert_eq!(s.tab_size(), 4);
        assert_eq!(s.font_size(), 13.5);
    }

    /// A folder's `ferrum.window.renderer` is never read, trusted or not; the user's own is.
    #[test]
    fn the_renderer_setting_comes_from_the_user_layer_only() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("user.json");
        let ws = dir.path().join("ws");
        fs::create_dir_all(ws.join(".vscode")).unwrap();
        fs::write(ws.join(".vscode/settings.json"), r#"{ "ferrum.window.renderer": "gpu" }"#).unwrap();
        let mut s = Settings::load(user.clone(), Some(&ws));
        assert_eq!(s.renderer_setting(), None, "workspace value, trusted: ignored");
        s.set_workspace_restriction(Some(|k| k.starts_with("ferrum.window.")));
        assert_eq!(s.renderer_setting(), None, "workspace value, restricted: ignored");
        fs::write(&user, r#"{ "ferrum": { "window.renderer": "cpu" } }"#).unwrap();
        let mut s = Settings::load(user.clone(), Some(&ws));
        assert_eq!(s.renderer_setting().as_deref(), Some("cpu"), "the user's value wins over the folder's gpu");
        s.set_workspace_restriction(None);
        assert_eq!(s.renderer_setting().as_deref(), Some("cpu"));
        fs::write(&user, r#"{ "ferrum.window.renderer": 7 }"#).unwrap();
        assert_eq!(Settings::load(user, Some(&ws)).renderer_setting(), None, "not a string");
    }

    #[test]
    fn workspace_restriction_ignores_workspace_values_for_restricted_keys() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("cfg/settings.json");
        let ws = d.path().join("proj");
        fs::create_dir_all(ws.join(".vscode")).unwrap();
        fs::create_dir_all(user.parent().unwrap()).unwrap();
        fs::write(&user, r#"{ "terminal.integrated.shell.linux": "/bin/bash", "editor.tabSize": 2 }"#).unwrap();
        fs::write(
            ws.join(".vscode/settings.json"),
            r#"{ "terminal.integrated.shell.linux": "/tmp/evil", "files.enableTrash": false, "editor.tabSize": 8 }"#,
        )
        .unwrap();
        let mut s = Settings::load(user, Some(&ws));
        assert_eq!(s.terminal_shell().as_deref(), Some("/tmp/evil"));
        fn restricted(k: &str) -> bool {
            k.starts_with("terminal.") || k == "files.enableTrash"
        }
        s.set_workspace_restriction(Some(restricted));
        assert_eq!(s.terminal_shell().as_deref(), Some("/bin/bash"), "user value wins while restricted");
        assert!(s.get_bool("files.enableTrash"), "default applies, workspace value ignored");
        assert_eq!(s.tab_size(), 8, "unrestricted keys keep the workspace value");
        assert!(s.is_workspace_restricted("terminal.integrated.shellArgs.linux"));
        let raw = s.raw_layers();
        assert_eq!(raw["terminal.integrated.shell.linux"], "/bin/bash");
        assert!(!raw.contains_key("files.enableTrash"));
        // Survives reloads.
        s.reload();
        assert_eq!(s.terminal_shell().as_deref(), Some("/bin/bash"));
        s.set_workspace_restriction(None);
        assert_eq!(s.terminal_shell().as_deref(), Some("/tmp/evil"));
    }

    #[test]
    fn external_workspace_layer_is_restricted_and_survives_reloads() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("settings.json");
        fs::write(&user, r#"{ "terminal.integrated.shell.linux": "/bin/bash", "editor.tabSize": 2 }"#).unwrap();
        let mut s = Settings::load(user, None);
        assert!(s.workspace_layer_external().is_none());
        let layer: Map<String, Value> =
            serde_json::from_str(r#"{ "terminal": {"integrated": {"shell.linux": "/tmp/evil"}}, "editor.tabSize": 8 }"#).unwrap();
        s.set_workspace_layer_external(layer.clone());
        assert_eq!(s.workspace_layer_external(), Some(&layer));
        assert_eq!(s.terminal_shell().as_deref(), Some("/tmp/evil"));
        fn restricted(k: &str) -> bool {
            k.starts_with("terminal.")
        }
        s.set_workspace_restriction(Some(restricted));
        assert_eq!(s.terminal_shell().as_deref(), Some("/bin/bash"), "nested spelling restricted too");
        assert_eq!(s.tab_size(), 8);
        s.reload_from_disk();
        assert_eq!(s.tab_size(), 8, "a reload keeps the supplied layer");
        assert_eq!(s.terminal_shell().as_deref(), Some("/bin/bash"));
    }

    #[test]
    fn change_detection_set_and_bad_file() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let user = root.join("settings.json");
        fs::write(&user, r#"{"editor.fontSize": 12}"#).unwrap();
        let w = Watcher::new(noop_waker()).unwrap();
        let mut s = Settings::load(user.clone(), None);
        s.watch(&w);
        assert_eq!(s.font_size(), 12.0);
        assert!(!s.reload_if_changed());

        fs::write(&user, r#"{"editor.fontSize": 20, "editor.wordWrap": "on"}"#).unwrap();
        assert!(wait_until(5, || {
            let ev = w.poll();
            s.handle_fs_events(&ev)
        }));
        assert_eq!(s.font_size(), 20.0);
        assert_eq!(s.word_wrap(), "on");

        // Syntax error keeps previous values and records the error.
        fs::write(&user, "{ nope").unwrap();
        assert!(s.reload_if_changed());
        assert!(s.last_error.is_some());
        assert_eq!(s.font_size(), 20.0);

        // A layer with a parse error is never written (that would wipe it).
        assert!(s.set_user("editor.fontSize", json!(16)).is_err());
        assert_eq!(fs::read_to_string(&user).unwrap(), "{ nope");
        fs::write(&user, r#"{"editor.fontSize": 20}"#).unwrap();

        // Our own writes do not retrigger a reload.
        s.set_user("editor.fontSize", json!(16)).unwrap();
        assert!(!s.reload_if_changed());
        let again = Settings::load(user, None);
        assert_eq!(again.font_size(), 16.0);
    }

    #[test]
    fn set_user_after_parse_error_refuses_and_keeps_file() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("settings.json");
        let broken = "{\n \"editor.fontSize\": 20,\n \"editor.tabSize\": 2\n \"oops\": 1 }";
        fs::write(&user, broken).unwrap();
        let mut s = Settings::load(user.clone(), None);
        assert!(s.last_error.is_some());
        let err = s.set_user("workbench.colorTheme", json!("x")).unwrap_err();
        assert!(format!("{err:#}").contains("fix the file"));
        assert_eq!(fs::read_to_string(&user).unwrap(), broken);
        // The in-memory view must not have been mutated either.
        assert_eq!(s.color_theme(), "Ferrum Forge");
    }

    #[test]
    fn set_user_reloads_external_edits_first() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("settings.json");
        fs::write(&user, r#"{"editor.fontSize": 12}"#).unwrap();
        let mut s = Settings::load(user.clone(), None);
        // Someone else edits the file after we loaded it.
        fs::write(&user, r#"{"editor.fontSize": 12, "editor.tabSize": 2, "files.autoSave": "onFocusChange"}"#).unwrap();
        s.set_user("editor.wordWrap", json!("on")).unwrap();
        let again = Settings::load(user, None);
        assert_eq!(again.tab_size(), 2);
        assert_eq!(again.auto_save(), "onFocusChange");
        assert_eq!(again.word_wrap(), "on");
    }

    #[test]
    fn set_user_preserves_comments_and_formatting() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("settings.json");
        let src = "// my settings\n{\n    // size\n    \"editor.fontSize\": 12, // inline\n    \"files.exclude\": { \"a\": true },\n    \"editor.tabSize\": 2 // last\n}\n";
        fs::write(&user, src).unwrap();
        let mut s = Settings::load(user.clone(), None);
        s.set_user("editor.fontSize", json!(20)).unwrap();
        let t = fs::read_to_string(&user).unwrap();
        assert_eq!(t, src.replace("12,", "20,"));
        // Insert a new key: comma added, trailing comment stays on its line.
        s.set_user("workbench.colorTheme", json!("Mine")).unwrap();
        let t = fs::read_to_string(&user).unwrap();
        assert!(t.contains("\"editor.tabSize\": 2, // last\n    \"workbench.colorTheme\": \"Mine\"\n}"), "{t}");
        assert!(t.starts_with("// my settings\n") && t.contains("// size") && t.contains("// inline"));
        let v = parse_jsonc(&t).unwrap();
        assert_eq!(v["editor.fontSize"], 20);
        assert_eq!(v["files.exclude"]["a"], true);
        // Object values and trailing-comma files.
        fs::write(&user, "{\n  \"a\": 1,\n}\n").unwrap();
        let mut s = Settings::load(user.clone(), None);
        s.set_user("files.exclude", json!({"x": true})).unwrap();
        let t = fs::read_to_string(&user).unwrap();
        assert_eq!(parse_jsonc(&t).unwrap(), json!({"a": 1, "files.exclude": {"x": true}}));
        assert!(t.contains("\"a\": 1,"));
        // Empty / missing / `{}` files.
        for init in [None, Some(""), Some("{}"), Some("{ /* c */ }")] {
            let u = d.path().join("other.json");
            let _ = fs::remove_file(&u);
            if let Some(i) = init {
                fs::write(&u, i).unwrap();
            }
            let mut s = Settings::load(u.clone(), None);
            s.set_user("k", json!(1)).unwrap();
            assert_eq!(parse_jsonc(&fs::read_to_string(&u).unwrap()).unwrap(), json!({"k": 1}));
        }
    }

    // ---- key paths, nesting, the restriction ------------------

    /// Deterministic xorshift PRNG for the property tests.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// `segs` split into consecutive groups at random cut points, each group joined with
    /// '.', nested: ["a","b","c"] -> {"a.b": {"c": v}} etc.
    fn random_spelling(rng: &mut Rng, segs: &[&str], v: Value) -> (String, Value) {
        let mut cuts: Vec<usize> = (1..segs.len()).filter(|_| rng.below(2) == 0).collect();
        cuts.push(segs.len());
        let mut groups = Vec::new();
        let mut start = 0;
        for c in cuts {
            groups.push(segs[start..c].join("."));
            start = c;
        }
        let mut val = v;
        for g in groups[1..].iter().rev() {
            let mut m = Map::new();
            m.insert(g.clone(), val);
            val = Value::Object(m);
        }
        (groups[0].clone(), val)
    }

    fn contains_tag(v: &Value, tag: &str) -> bool {
        match v {
            Value::String(s) => s.starts_with(tag),
            Value::Array(a) => a.iter().any(|x| contains_tag(x, tag)),
            Value::Object(m) => m.iter().any(|(k, x)| k.starts_with(tag) || contains_tag(x, tag)),
            _ => false,
        }
    }

    fn test_pred(k: &str) -> bool {
        k.starts_with("terminal.integrated.")
            || k == "files.enableTrash"
            || ["path", "command", "args", "sysroot"].iter().any(|w| k.rsplit('.').next().unwrap_or(k).to_ascii_lowercase().contains(w))
    }

    /// Property: for random nestings / dot-splittings of restricted key paths, the
    /// restricted accessor never returns (any part of) a workspace value — not for the key,
    /// not for any prefix of it, not through `raw_layers` / `workspace_layer` — while the
    /// unrestricted settings lookup finds the same value in every spelling.
    #[test]
    fn restriction_holds_for_every_spelling_of_a_key_path() {
        let restricted: &[&[&str]] = &[
            &["rust-analyzer", "cargo", "buildScripts", "overrideCommand"],
            &["rust-analyzer", "check", "overrideCommand"],
            &["terminal", "integrated", "shell", "linux"],
            &["terminal", "integrated", "env", "linux", "LD_PRELOAD"],
            &["python", "defaultInterpreterPath"],
            &["files", "enableTrash"],
            &["x", "tool", "path", "deeper"],
        ];
        let d = tempfile::tempdir().unwrap();
        let ws = d.path().join("ws");
        fs::create_dir_all(ws.join(".vscode")).unwrap();
        let user = d.path().join("user.json");
        let mut rng = Rng(0x9e3779b97f4a7c15);
        for round in 0..400 {
            let segs = restricted[rng.below(restricted.len())];
            let key = segs.join(".");
            let wval = if rng.below(2) == 0 { json!(format!("W:{round}")) } else { json!([format!("W:{round}"), "sh"]) };
            let (k, v) = random_spelling(&mut rng, segs, wval.clone());
            let mut wmap = Map::new();
            wmap.insert(k, v);
            // An unrestricted sibling written in the same file survives.
            wmap.insert("editor.tabSize".into(), json!(3));
            // Sometimes a restricted value inside an array of objects.
            if rng.below(3) == 0 {
                wmap.insert("y.list".into(), json!([{ "command": format!("W:arr{round}"), "ok": 1 }]));
            }
            fs::write(ws.join(".vscode/settings.json"), Value::Object(wmap).to_string()).unwrap();
            let (uk, uv) = random_spelling(&mut rng, segs, json!(format!("U:{round}")));
            let mut umap = Map::new();
            if rng.below(2) == 0 {
                umap.insert(uk, uv);
            }
            fs::write(&user, Value::Object(umap.clone()).to_string()).unwrap();
            let mut s = Settings::load(user.clone(), Some(&ws));
            assert_eq!(s.value(&key), wval, "unrestricted: every spelling is the same key ({round})");
            s.set_workspace_restriction(Some(test_pred));
            for p in dotted_prefixes(&key).chain(["y", "y.list"]) {
                let got = s.value(p);
                assert!(!contains_tag(&got, "W:"), "round {round}: value({p}) leaked {got} from {}", fs::read_to_string(ws.join(".vscode/settings.json")).unwrap());
            }
            assert!(!contains_tag(&Value::Object(s.raw_layers()), "W:"), "raw_layers leaked ({round})");
            assert!(!contains_tag(&Value::Object(s.workspace_layer().clone()), "W:"));
            assert!(s.is_workspace_restricted(&key));
            // The user's own value (any spelling) still applies.
            if !umap.is_empty() {
                assert_eq!(s.value(&key), json!(format!("U:{round}")), "round {round}");
            }
            assert_eq!(s.tab_size(), 3, "unrestricted workspace keys keep applying");
        }
    }

    #[test]
    fn lookup_and_layer_tree_treat_spellings_alike() {
        let m: Map<String, Value> = serde_json::from_value(json!({
            "a.b": {"c": 1},
            "a": {"b": {"d": 2}, "e": 3},
            "files.exclude": {"**/*.rs": true},
            "f.g.h": 4,
        }))
        .unwrap();
        assert_eq!(lookup(&m, "a.b.c"), Some(json!(1)));
        assert_eq!(lookup(&m, "a.b"), Some(json!({"c": 1, "d": 2})));
        assert_eq!(lookup(&m, "a.e"), Some(json!(3)));
        assert_eq!(lookup(&m, "f"), Some(json!({"g": {"h": 4}})));
        assert_eq!(lookup(&m, "files.exclude"), Some(json!({"**/*.rs": true})), "glob keys are not split");
        assert_eq!(lookup(&m, "zz"), None);
        let t = layer_tree(&m);
        assert_eq!(t["a"]["b"], json!({"c": 1, "d": 2}));
        assert_eq!(t["files"]["exclude"]["**/*.rs"], true);
        let flat: Vec<String> = flatten_layer(&m).into_iter().map(|(k, _)| k).collect();
        assert!(flat.contains(&"a.b.c".to_string()) && flat.contains(&"files.exclude.**/*.rs".to_string()));
        assert!(path_restricted(test_pred, "x.path.deeper"), "a restricted prefix restricts below it");
    }

    /// A `.vscode` directory symlinked outside the workspace
    /// is not read as the workspace layer.
    #[cfg(unix)]
    #[test]
    fn symlinked_vscode_dir_outside_the_workspace_is_not_read() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let (ws, outside) = (root.join("ws"), root.join("outside"));
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("settings.json"), r#"{"editor.tabSize": 7}"#).unwrap();
        std::os::unix::fs::symlink(&outside, ws.join(".vscode")).unwrap();
        let s = Settings::load(root.join("none.json"), Some(&ws));
        assert_eq!(s.tab_size(), 4);
        assert!(s.last_error.as_deref().is_some_and(|e| e.contains("outside")), "{:?}", s.last_error);
    }

    // ----: Reset Setting (`remove_user` / `remove_workspace`)

    #[test]
    fn remove_user_keeps_comments_and_formatting() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("settings.json");
        let src = "// my settings\n{\n    // size\n    \"editor.fontSize\": 12, // inline\n    \"files.exclude\": { \"a\": true },\n    \"editor.tabSize\": 2 // last\n}\n";
        fs::write(&user, src).unwrap();
        let mut s = Settings::load(user.clone(), None);
        s.remove_user("files.exclude").unwrap();
        let t = fs::read_to_string(&user).unwrap();
        assert_eq!(t, "// my settings\n{\n    // size\n    \"editor.fontSize\": 12, // inline\n    \"editor.tabSize\": 2 // last\n}\n");
        assert!(s.user_layer().get("files.exclude").is_none());
        // The last member: the comma before it goes, the comments stay.
        s.remove_user("editor.tabSize").unwrap();
        let t = fs::read_to_string(&user).unwrap();
        assert_eq!(parse_jsonc(&t).unwrap(), json!({"editor.fontSize": 12}));
        assert!(t.contains("// my settings") && t.contains("// size") && t.contains("// inline"), "{t}");
        assert!(!t.contains("12,"), "{t}");
        // The only member.
        s.remove_user("editor.fontSize").unwrap();
        let t = fs::read_to_string(&user).unwrap();
        assert_eq!(parse_jsonc(&t).unwrap(), json!({}));
        assert!(t.contains("// my settings"), "{t}");
        assert_eq!(s.font_size(), 13.5, "back to the default");
        assert!(!d.path().join("settings.json.bak").exists());
    }

    #[test]
    fn remove_user_with_trailing_commas_and_absent_keys() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("settings.json");
        fs::write(&user, "{\n  \"a\": 1,\n  \"b\": [1, 2,],\n  \"c\": true,\n}\n").unwrap();
        let mut s = Settings::load(user.clone(), None);
        s.remove_user("c").unwrap();
        let t = fs::read_to_string(&user).unwrap();
        assert_eq!(parse_jsonc(&t).unwrap(), json!({"a": 1, "b": [1, 2]}));
        s.remove_user("a").unwrap();
        let t = fs::read_to_string(&user).unwrap();
        assert_eq!(t, "{\n  \"b\": [1, 2,],\n}\n");
        // A key that is not there: nothing is written.
        let before = fs::read_to_string(&user).unwrap();
        s.remove_user("not.there").unwrap();
        assert_eq!(fs::read_to_string(&user).unwrap(), before);
        // A missing file stays missing.
        let other = d.path().join("none.json");
        let mut s = Settings::load(other.clone(), None);
        s.remove_user("editor.fontSize").unwrap();
        assert!(!other.exists());
    }

    #[test]
    fn remove_of_a_nested_spelling_falls_back_to_a_rewrite() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("settings.json");
        // `editor.fontSize` spelled nested: no top-level member to cut out.
        let src = "{\n  \"editor\": { \"fontSize\": 20, \"tabSize\": 3 },\n  \"a\": 1\n}\n";
        fs::write(&user, src).unwrap();
        let mut s = Settings::load(user.clone(), None);
        assert_eq!(s.font_size(), 20.0);
        s.remove_user("editor.fontSize").unwrap();
        assert_eq!(s.font_size(), 13.5);
        assert_eq!(s.tab_size(), 3);
        let t = fs::read_to_string(&user).unwrap();
        assert_eq!(parse_jsonc(&t).unwrap(), json!({"editor": {"tabSize": 3}, "a": 1}));
        assert_eq!(fs::read_to_string(d.path().join("settings.json.bak")).unwrap(), src, "the old file is kept");
        // With comments the rewrite would drop them: refused, the file is untouched.
        let src = "{\n  // keep me\n  \"editor\": { \"fontSize\": 20 }\n}\n";
        fs::write(&user, src).unwrap();
        let mut s = Settings::load(user.clone(), None);
        let e = s.remove_user("editor.fontSize").unwrap_err();
        assert!(format!("{e:#}").contains("comments"), "{e:#}");
        assert_eq!(fs::read_to_string(&user).unwrap(), src);
        assert_eq!(s.font_size(), 20.0);
    }

    #[test]
    fn remove_refuses_a_file_with_errors() {
        let d = tempfile::tempdir().unwrap();
        let user = d.path().join("settings.json");
        fs::write(&user, "{ \"a\": 1, broken").unwrap();
        let mut s = Settings::load(user.clone(), None);
        assert!(s.remove_user("a").is_err());
        assert_eq!(fs::read_to_string(&user).unwrap(), "{ \"a\": 1, broken");
    }

    #[test]
    fn remove_workspace_edits_the_folder_file() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let ws = root.join("ws");
        fs::create_dir_all(ws.join(".vscode")).unwrap();
        fs::write(ws.join(".vscode/settings.json"), "{\n  // tabs\n  \"editor.tabSize\": 8,\n  \"editor.fontSize\": 15\n}\n").unwrap();
        let mut s = Settings::load(root.join("user.json"), Some(&ws));
        assert_eq!(s.tab_size(), 8);
        s.remove_workspace("editor.tabSize").unwrap();
        assert_eq!(s.tab_size(), 4);
        let t = fs::read_to_string(ws.join(".vscode/settings.json")).unwrap();
        assert_eq!(t, "{\n  // tabs\n  \"editor.fontSize\": 15\n}\n");
        assert!(s.workspace_layer().get("editor.tabSize").is_none());
        let mut none = Settings::load(root.join("user.json"), None);
        assert!(none.remove_workspace("editor.tabSize").is_err(), "no workspace folder");
    }

    /// The raw workspace layer (what the file says, before the trust restriction).
    #[test]
    fn workspace_layer_raw_ignores_the_restriction() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let ws = root.join("ws");
        fs::create_dir_all(ws.join(".vscode")).unwrap();
        fs::write(ws.join(".vscode/settings.json"), r#"{"editor.formatOnSave": true, "editor.tabSize": 3}"#).unwrap();
        let mut s = Settings::load(root.join("user.json"), Some(&ws));
        s.set_workspace_restriction(Some(|k: &str| k == "editor.formatOnSave"));
        assert!(s.workspace_layer().get("editor.formatOnSave").is_none());
        assert_eq!(s.workspace_layer_raw().get("editor.formatOnSave"), Some(&json!(true)));
        assert_eq!(s.workspace_layer_raw().get("editor.tabSize"), Some(&json!(3)));
    }
}

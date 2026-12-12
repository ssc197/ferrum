//! What the Settings editor lists and shows, from the schema and the settings layers:
//! sections, the value displayed in a scope, the Modified rule, the
//! Restricted Mode note.

use super::search::{self, Query};
use crate::workbench::Workbench;
use ferrum_workspace::settings::lookup;
use ferrum_workspace::settings_schema::{self as schema, Category, Kind, SCHEMA, Scope as DefScope, SettingDef};
use serde_json::{Map, Value};
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    User,
    Workspace,
}

impl Scope {
    pub fn name(self) -> &'static str {
        match self {
            Scope::User => "user",
            Scope::Workspace => "workspace",
        }
    }
    pub fn parse(s: &str) -> Option<Scope> {
        match s {
            "user" => Some(Scope::User),
            "workspace" => Some(Scope::Workspace),
            _ => None,
        }
    }
}

/// A section of the unfiltered list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Common,
    Cat(Category),
}

impl Section {
    pub fn id(self) -> &'static str {
        match self {
            Section::Common => "common",
            Section::Cat(c) => c.id(),
        }
    }
    pub fn title(self) -> &'static str {
        match self {
            Section::Common => "Commonly used",
            Section::Cat(c) => c.title(),
        }
    }
    /// The navigation, in order.
    pub fn all() -> Vec<Section> {
        std::iter::once(Section::Common).chain(Category::ALL.iter().map(|c| Section::Cat(*c))).collect()
    }
}

/// The list the editor shows: rows in order with their section; a search gives one flat
/// list under `heading`.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub rows: Vec<(Option<Section>, &'static SettingDef)>,
    pub heading: Option<String>,
}

impl Listing {
    pub fn flat(&self) -> bool {
        self.heading.is_some()
    }
    /// Keys in order, each once.
    pub fn keys(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        for (_, d) in &self.rows {
            if !out.contains(&d.key) {
                out.push(d.key);
            }
        }
        out
    }
}

/// The built-in defaults, built once.
pub fn defaults() -> &'static Map<String, Value> {
    static D: OnceLock<Map<String, Value>> = OnceLock::new();
    D.get_or_init(|| match ferrum_workspace::settings::default_settings() {
        Value::Object(m) => m,
        _ => Map::new(),
    })
}

/// Can this window use the Workspace scope? (A local folder: its `.vscode/settings.json`.)
pub fn workspace_available(wb: &Workbench) -> bool {
    wb.settings.workspace_path().is_some()
}

/// The schema entries listed in `scope` (no user-only setting in the Workspace scope).
pub fn defs_in(scope: Scope) -> Vec<&'static SettingDef> {
    SCHEMA.iter().filter(|d| scope == Scope::User || d.scope == DefScope::Both).collect()
}

/// The layer `scope` writes, as read (the workspace file before the trust restriction:
/// what the file says, as the JSON editor shows it).
pub fn layer(wb: &Workbench, scope: Scope) -> &Map<String, Value> {
    match scope {
        Scope::User => wb.settings.user_layer(),
        Scope::Workspace => wb.settings.workspace_layer_raw(),
    }
}

/// VS Code's rule: the key is present in the scope's file, even with the default's value. A
/// front entry is never modified (no file holds it).
pub fn is_modified(wb: &Workbench, scope: Scope, key: &str) -> bool {
    !schema::find(key).is_some_and(|d| d.front) && lookup(layer(wb, scope), key).is_some()
}

/// Modified in the workspace file while the User scope is shown.
pub fn also_in_workspace(wb: &Workbench, def: &SettingDef) -> bool {
    def.scope == DefScope::Both && workspace_available(wb) && lookup(wb.settings.workspace_layer_raw(), def.key).is_some()
}

/// The value shown in `scope`: that layer's value if it has the key, else the value of
/// the layers below (defaults for User; defaults + User for Workspace). A value of the
/// wrong type shows the default.
pub fn value(wb: &Workbench, scope: Scope, def: &SettingDef) -> Value {
    // a front entry shows the state it fronts, never a file's value
    if def.front {
        return front_value(wb, def);
    }
    let user = lookup(wb.settings.user_layer(), def.key);
    let ws = (scope == Scope::Workspace).then(|| lookup(wb.settings.workspace_layer_raw(), def.key)).flatten();
    let d = defaults().get(def.key).cloned().unwrap_or(Value::Null);
    ws.or(user).filter(|v| schema::value_fits(def, v)).unwrap_or(d)
}

/// A front entry's value, from the app (`null` while it is not known).
fn front_value(wb: &Workbench, def: &SettingDef) -> Value {
    match def.key {
        schema::VAULT_PROTECTION => crate::vault::protect::setting_value_here(wb),
        _ => Value::Null,
    }
}

/// Is the front entry `def` listed in this window? (A non-front entry always is.)
pub fn front_listed(wb: &Workbench, def: &SettingDef) -> bool {
    match def.key {
        _ if !def.front => true,
        schema::VAULT_PROTECTION => crate::vault::protect::setting_listed(wb),
        _ => false,
    }
}

/// The values a menu of `def` offers in this window: all of its choices, a front entry's only
/// those the app offers.
pub fn choices_here(wb: &Workbench, def: &SettingDef) -> Vec<&'static str> {
    let all: Vec<&'static str> = match def.kind {
        Kind::Enum(c) | Kind::Segmented(c) => c.iter().map(|c| c.0).collect(),
        _ => Vec::new(),
    };
    match def.key {
        _ if !def.front => all,
        schema::VAULT_PROTECTION => {
            let here = crate::vault::protect::setting_choices_here(wb);
            all.into_iter().filter(|v| here.contains(v)).collect()
        }
        _ => Vec::new(),
    }
}

/// The note under a setting: in the Workspace scope of an untrusted folder, the settings
/// the trust restriction ignores.
pub fn note(wb: &Workbench, scope: Scope, def: &SettingDef) -> Option<&'static str> {
    (scope == Scope::Workspace && wb.settings.is_workspace_restricted(def.key)).then_some("Ignored in Restricted Mode")
}

/// The list for `scope` and `query`.
pub fn listing(wb: &Workbench, scope: Scope, query: &str) -> Listing {
    let defs: Vec<&'static SettingDef> = defs_in(scope).into_iter().filter(|d| front_listed(wb, d)).collect();
    match search::parse(query) {
        Query::All => {
            let mut rows = Vec::new();
            for sec in Section::all() {
                for d in defs.iter().copied().filter(|d| match sec {
                    Section::Common => d.common,
                    Section::Cat(c) => d.category == c,
                }) {
                    rows.push((Some(sec), d));
                }
            }
            Listing { rows, heading: None }
        }
        q => {
            let found = search::filter(&defs, &q, |k| is_modified(wb, scope, k));
            let heading = match found.len() {
                0 => "No settings found".to_string(),
                1 => "1 setting found".to_string(),
                n => format!("{n} settings found"),
            };
            Listing { rows: found.into_iter().map(|d| (None, d)).collect(), heading: Some(heading) }
        }
    }
}

/// The schema entry of `key`.
pub fn def(key: &str) -> Option<&'static SettingDef> {
    schema::find(key)
}

/// A setting edited as text (Number, Text).
pub fn is_field(def: &SettingDef) -> bool {
    matches!(def.kind, Kind::Number { .. } | Kind::Text)
}

/// The text a Number / Text field starts with.
pub fn field_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

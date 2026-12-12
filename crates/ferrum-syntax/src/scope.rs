//! Interned highlight scopes and the capture-name to TextMate-scope mapping.

use std::collections::HashMap;
use std::sync::Mutex;

/// Interned tree-sitter capture name (e.g. `keyword.control`, `function.method`).
///
/// Ids are process-global and stable once handed out, so a `ScopeId` can be cached in
/// highlight spans and resolved against any [`crate::Theme`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ScopeId(pub u16);

struct Interner {
    names: Vec<&'static str>,
    map: HashMap<&'static str, u16>,
}

/// Capture names interned up front so ids for common scopes are small and stable.
const CORE: &[&str] = &[
    "comment",
    "comment.documentation",
    "string",
    "string.escape",
    "string.special",
    "string.special.key",
    "keyword",
    "keyword.control",
    "keyword.operator",
    "keyword.function",
    "operator",
    "function",
    "function.builtin",
    "function.method",
    "function.macro",
    "type",
    "type.builtin",
    "constructor",
    "variable",
    "variable.builtin",
    "variable.parameter",
    "property",
    "constant",
    "constant.builtin",
    "constant.numeric",
    "number",
    "boolean",
    "punctuation",
    "punctuation.bracket",
    "punctuation.delimiter",
    "punctuation.special",
    "attribute",
    "tag",
    "namespace",
    "label",
    "escape",
    "embedded",
    "text.title",
    "text.literal",
    "text.emphasis",
    "text.strong",
    "text.uri",
    "text.reference",
    "none",
];

static INTERNER: Mutex<Option<Interner>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Interner) -> R) -> R {
    let mut g = INTERNER.lock().unwrap_or_else(|e| e.into_inner());
    let i = g.get_or_insert_with(|| {
        let mut i = Interner {
            names: Vec::new(),
            map: HashMap::new(),
        };
        for n in CORE {
            i.push(n);
        }
        i
    });
    f(i)
}

impl Interner {
    fn push(&mut self, name: &str) -> u16 {
        if let Some(&id) = self.map.get(name) {
            return id;
        }
        let id = self.names.len().min(u16::MAX as usize) as u16;
        if self.names.len() >= u16::MAX as usize {
            return id;
        }
        let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
        self.names.push(leaked);
        self.map.insert(leaked, id);
        id
    }
}

impl ScopeId {
    /// Intern a capture name.
    pub fn intern(name: &str) -> ScopeId {
        ScopeId(with(|i| i.push(name)))
    }

    /// Look up an already-interned name without creating it.
    pub fn lookup(name: &str) -> Option<ScopeId> {
        with(|i| i.map.get(name).copied()).map(ScopeId)
    }

    /// The capture name this id was interned from.
    pub fn name(self) -> &'static str {
        with(|i| i.names.get(self.0 as usize).copied().unwrap_or(""))
    }

    /// Number of scopes interned so far (ids are `0..count`).
    pub fn count() -> usize {
        with(|i| i.names.len())
    }

    /// TextMate scope stack (broad to specific) used to resolve a theme style.
    pub fn textmate_scopes(self) -> Vec<String> {
        textmate_scopes(self.name())
    }
}

/// Explicit capture-name to TextMate-scope-stack table. Each stack is ordered broad to
/// specific; at theme-resolution time the deepest matching entry wins.
const MAP: &[(&str, &[&str])] = &[
    ("comment", &["comment"]),
    (
        "comment.documentation",
        &["comment", "comment.block.documentation"],
    ),
    ("comment.block", &["comment", "comment.block"]),
    ("comment.line", &["comment", "comment.line"]),
    ("string", &["string"]),
    ("string.special", &["string", "string.special"]),
    ("string.special.key", &["support.type.property-name"]),
    (
        "string.special.symbol",
        &["string", "constant.other.symbol"],
    ),
    ("string.escape", &["constant.character.escape"]),
    ("string.regexp", &["string.regexp"]),
    ("escape", &["constant.character.escape"]),
    ("character", &["string", "constant.character"]),
    ("keyword", &["keyword"]),
    ("keyword.control", &["keyword", "keyword.control"]),
    (
        "keyword.conditional",
        &["keyword", "keyword.control.conditional"],
    ),
    ("keyword.repeat", &["keyword", "keyword.control.loop"]),
    ("keyword.return", &["keyword", "keyword.control.flow"]),
    ("keyword.import", &["keyword", "keyword.control.import"]),
    (
        "keyword.exception",
        &["keyword", "keyword.control.trycatch"],
    ),
    ("keyword.operator", &["keyword", "keyword.operator"]),
    ("keyword.function", &["keyword", "storage.type.function"]),
    ("keyword.type", &["keyword", "storage.type"]),
    ("keyword.modifier", &["keyword", "storage.modifier"]),
    ("keyword.storage", &["keyword", "storage.type"]),
    ("operator", &["keyword.operator"]),
    ("function", &["entity.name.function"]),
    ("function.call", &["entity.name.function"]),
    (
        "function.method",
        &["entity.name.function", "entity.name.function.method"],
    ),
    (
        "function.builtin",
        &["entity.name.function", "support.function.builtin"],
    ),
    (
        "function.macro",
        &["entity.name.function", "entity.name.function.macro"],
    ),
    (
        "function.special",
        &["entity.name.function", "support.function"],
    ),
    ("type", &["entity.name.type"]),
    (
        "type.builtin",
        &["entity.name.type", "support.type.primitive"],
    ),
    ("type.qualifier", &["storage.modifier"]),
    (
        "constructor",
        &["entity.name.type", "entity.name.function.constructor"],
    ),
    ("variable", &["variable"]),
    ("variable.builtin", &["variable", "variable.language"]),
    ("variable.parameter", &["variable", "variable.parameter"]),
    ("variable.member", &["variable", "variable.other.property"]),
    ("property", &["variable", "variable.other.property"]),
    ("field", &["variable", "variable.other.property"]),
    ("constant", &["variable.other.constant"]),
    ("constant.builtin", &["constant.language"]),
    ("constant.numeric", &["constant.numeric"]),
    ("constant.character", &["constant.character"]),
    (
        "boolean",
        &["constant.language", "constant.language.boolean"],
    ),
    ("number", &["constant.numeric"]),
    ("float", &["constant.numeric", "constant.numeric.float"]),
    ("punctuation", &["punctuation"]),
    (
        "punctuation.bracket",
        &["punctuation", "punctuation.definition.bracket"],
    ),
    (
        "punctuation.delimiter",
        &["punctuation", "punctuation.separator"],
    ),
    (
        "punctuation.special",
        &["punctuation", "punctuation.special"],
    ),
    ("delimiter", &["punctuation", "punctuation.separator"]),
    ("attribute", &["entity.other.attribute-name"]),
    ("attribute.builtin", &["entity.other.attribute-name"]),
    ("tag", &["entity.name.tag"]),
    ("tag.attribute", &["entity.other.attribute-name"]),
    ("tag.delimiter", &["punctuation.definition.tag"]),
    ("tag.error", &["invalid.illegal"]),
    ("namespace", &["entity.name.namespace"]),
    ("module", &["entity.name.namespace"]),
    ("label", &["entity.name.label"]),
    ("embedded", &["meta.embedded"]),
    ("supports", &["keyword.control.at-rule"]),
    ("media", &["keyword.control.at-rule"]),
    ("keyframes", &["keyword.control.at-rule"]),
    ("import", &["keyword.control.at-rule"]),
    ("charset", &["keyword.control.at-rule"]),
    ("text", &["text"]),
    ("text.title", &["markup.heading"]),
    ("text.literal", &["markup.inline.raw"]),
    ("text.emphasis", &["markup.italic"]),
    ("text.strong", &["markup.bold"]),
    ("text.uri", &["markup.underline.link"]),
    ("text.reference", &["string.other.link"]),
];

/// Map a tree-sitter capture name to a TextMate scope stack (broad to specific).
///
/// Exact entries win; otherwise trailing dotted segments are stripped until a table
/// entry matches; otherwise the capture name itself is used as the scope.
pub fn textmate_scopes(capture: &str) -> Vec<String> {
    let mut name = capture;
    loop {
        if let Some((_, scopes)) = MAP.iter().find(|(k, _)| *k == name) {
            return scopes.iter().map(|s| (*s).to_owned()).collect();
        }
        match name.rfind('.') {
            Some(i) => name = &name[..i],
            None => break,
        }
    }
    vec![capture.to_owned()]
}

/// Whether a capture name should produce a visible scope at all.
pub(crate) fn capture_is_highlight(name: &str) -> bool {
    !(name.starts_with('_')
        || name.starts_with("injection.")
        || name.starts_with("local.")
        || matches!(
            name,
            "local" | "spell" | "nospell" | "conceal" | "injection" | "indent" | "fold"
        ))
}

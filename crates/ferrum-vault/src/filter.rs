//! Filter words of the Connections section: free terms plus `env:`, `project:` and
//! `state:`. Names and references come from [`crate::model`]; no grammar lives here.

use crate::model::{Instance, Template};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateWord {
    Error,
    NoKeys,
    Off,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filter {
    pub terms: Vec<String>,
    pub env: Vec<String>,
    pub project: Vec<String>,
    pub state: Vec<StateWord>,
}

impl Filter {
    /// Words split on whitespace and lower-cased. Any other word (an unknown `a:b` too)
    /// is a term.
    pub fn parse(text: &str) -> Filter {
        let mut f = Filter::default();
        for raw in text.split_whitespace() {
            let w = raw.to_lowercase();
            if let Some(v) = w.strip_prefix("env:").filter(|v| !v.is_empty()) {
                f.env.push(v.to_string());
            } else if let Some(v) = w.strip_prefix("project:").filter(|v| !v.is_empty()) {
                f.project.push(v.to_string());
            } else if let Some(s) = w.strip_prefix("state:").and_then(|v| match v {
                "error" => Some(StateWord::Error),
                "nokeys" => Some(StateWord::NoKeys),
                "off" => Some(StateWord::Off),
                _ => None,
            }) {
                f.state.push(s);
            } else {
                f.terms.push(w);
            }
        }
        f
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.env.is_empty() && self.project.is_empty() && self.state.is_empty()
    }

    /// Every word must hold. A term is a substring of the template's name or description,
    /// the project's name or label, or the environment's name.
    pub fn matches(&self, t: &Template, i: &Instance, on_for_folder: bool) -> bool {
        self.for_template(t, on_for_folder).matches(i)
    }

    /// [`Filter::matches`] for the instances of `t`, with what depends on the template alone
    /// worked out once (the section matches up to 10 000 instances per key typed).
    pub fn for_template<'a>(&'a self, t: &'a Template, on_for_folder: bool) -> ForTemplate<'a> {
        let in_template = self.terms.iter().map(|term| contains_lower(&t.name, term) || contains_lower(&t.description, term)).collect();
        let secrets = if self.state.contains(&StateWord::NoKeys) { t.secret_fields() } else { Vec::new() };
        ForTemplate { f: self, in_template, secrets, on_for_folder }
    }

    /// A template without instances: terms against its name and description; `state:off`
    /// when it is off; any `env:` or `project:` word excludes it.
    pub fn matches_template(&self, t: &Template, on_for_folder: bool) -> bool {
        if !self.env.is_empty() || !self.project.is_empty() {
            return false;
        }
        let name = t.name.to_lowercase();
        let desc = t.description.to_lowercase();
        self.terms.iter().all(|term| name.contains(term.as_str()) || desc.contains(term.as_str()))
            && self.state.iter().all(|s| matches!(s, StateWord::Off) && !on_for_folder)
    }
}

/// A [`Filter`] bound to one template ([`Filter::for_template`]).
pub struct ForTemplate<'a> {
    f: &'a Filter,
    /// Per term: does the template's name or description hold it?
    in_template: Vec<bool>,
    /// The template's secret fields (for `state:nokeys` only).
    secrets: Vec<&'a str>,
    on_for_folder: bool,
}

impl ForTemplate<'_> {
    /// [`Filter::matches`] of an instance of the template; allocates nothing for ASCII text.
    pub fn matches(&self, i: &Instance) -> bool {
        let hay = [i.project.as_deref(), i.label.as_deref(), Some(i.environment.as_str())];
        let f = self.f;
        f.terms.iter().zip(&self.in_template).all(|(term, &held)| held || hay.iter().flatten().any(|h| contains_lower(h, term)))
            && f.env.iter().all(|e| eq_lower(&i.environment, e))
            && f.project.iter().all(|p| i.project.as_deref().is_some_and(|ip| eq_lower(ip, p)))
            && f.state.iter().all(|s| match s {
                StateWord::Error => i.last_test.as_ref().is_some_and(|l| !l.ok),
                StateWord::NoKeys => self.secrets.iter().any(|f| !i.fields_set.contains_key(*f)),
                StateWord::Off => !self.on_for_folder,
            })
    }
}

/// `hay.to_lowercase().contains(needle)` (`needle` is lower-case already), without the
/// allocation when `hay` is ASCII: its lower case is then byte for byte its ASCII one.
fn contains_lower(hay: &str, needle: &str) -> bool {
    if !hay.is_ascii() {
        return hay.to_lowercase().contains(needle);
    }
    if !hay.bytes().any(|b| b.is_ascii_uppercase()) {
        return hay.contains(needle);
    }
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    n.is_empty() || h.windows(n.len()).any(|w| w.iter().zip(n).all(|(a, b)| a.to_ascii_lowercase() == *b))
}

/// `s.to_lowercase() == lower`, without the allocation when `s` is ASCII.
fn eq_lower(s: &str, lower: &str) -> bool {
    if !s.is_ascii() {
        return s.to_lowercase() == lower;
    }
    s.len() == lower.len() && s.bytes().zip(lower.bytes()).all(|(a, b)| a.to_ascii_lowercase() == b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ascii_fast_paths_agree_with_to_lowercase() {
        let hays = ["Catalog services", "p12-abcdefghijklmnopqrstuvwxyz", "PROD", "Zürich Büro", "İstanbul", "", "a"];
        let needles = ["catalog", "services", "p12-abc", "xyz", "prod", "zürich", "büro", "i̇stanbul", "x", "a", "aa"];
        for h in hays {
            for n in needles {
                assert_eq!(contains_lower(h, n), h.to_lowercase().contains(n), "{h:?} contains {n:?}");
                assert_eq!(eq_lower(h, n), h.to_lowercase() == n, "{h:?} == {n:?}");
            }
        }
    }
}

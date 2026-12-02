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
        let hay = [
            Some(t.name.as_str()),
            Some(t.description.as_str()),
            i.project.as_deref(),
            i.label.as_deref(),
            Some(i.environment.as_str()),
        ];
        let hay: Vec<String> = hay.into_iter().flatten().map(str::to_lowercase).collect();
        self.terms.iter().all(|term| hay.iter().any(|h| h.contains(term.as_str())))
            && self.env.iter().all(|e| *e == i.environment.to_lowercase())
            && self.project.iter().all(|p| i.project.as_deref().is_some_and(|ip| ip.to_lowercase() == *p))
            && self.state.iter().all(|s| match s {
                StateWord::Error => i.last_test.as_ref().is_some_and(|l| !l.ok),
                StateWord::NoKeys => t.secret_fields().iter().any(|f| !i.fields_set.contains_key(*f)),
                StateWord::Off => !on_for_folder,
            })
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

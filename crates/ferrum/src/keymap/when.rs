//! VS Code `when` clause evaluation: identifiers, `!`, `&&`, `||`, parentheses,
//! `==` / `!=` against string literals, and `true` / `false`.

use std::collections::HashMap;

/// Context values the `when` evaluator reads. Missing keys are false / empty.
#[derive(Clone, Debug, Default)]
pub struct ContextKeys {
    bools: HashMap<String, bool>,
    strings: HashMap<String, String>,
    /// Keys that are true and come from a table of static strings (the feature switches): no
    /// allocation per key event.
    statics: [&'static str; 8],
    n_statics: usize,
}

impl ContextKeys {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set(&mut self, key: &str, v: bool) {
        self.bools.insert(key.to_string(), v);
    }
    /// A key that is true, named by a static string (room for 8; more are ignored).
    pub fn set_static_true(&mut self, key: &'static str) {
        if let Some(slot) = self.statics.get_mut(self.n_statics) {
            *slot = key;
            self.n_statics += 1;
        }
    }
    fn is_static(&self, key: &str) -> bool {
        self.statics[..self.n_statics].contains(&key)
    }
    pub fn set_str(&mut self, key: &str, v: &str) {
        self.strings.insert(key.to_string(), v.to_string());
    }
    pub fn get(&self, key: &str) -> bool {
        if let Some(b) = self.bools.get(key) {
            return *b;
        }
        if self.is_static(key) {
            return true;
        }
        self.strings.get(key).is_some_and(|s| !s.is_empty())
    }
    pub fn get_str(&self, key: &str) -> String {
        if let Some(s) = self.strings.get(key) {
            return s.clone();
        }
        if self.is_static(key) {
            return "true".into();
        }
        match self.bools.get(key) {
            Some(true) => "true".into(),
            Some(false) => "false".into(),
            None => String::new(),
        }
    }
    /// All keys that are currently true (for dump-state / debugging).
    pub fn true_keys(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .bools
            .iter()
            .filter(|(_, b)| **b)
            .map(|(k, _)| k.clone())
            .collect();
        v.extend(self.statics[..self.n_statics].iter().map(|k| k.to_string()));
        v.sort();
        v
    }
}

/// A parsed `when` expression.
#[derive(Clone, Debug, PartialEq)]
pub enum When {
    True,
    False,
    Key(String),
    Not(Box<When>),
    And(Box<When>, Box<When>),
    Or(Box<When>, Box<When>),
    Eq(String, String),
    Ne(String, String),
}

impl When {
    pub fn eval(&self, ctx: &ContextKeys) -> bool {
        match self {
            When::True => true,
            When::False => false,
            When::Key(k) => ctx.get(k),
            When::Not(e) => !e.eval(ctx),
            When::And(a, b) => a.eval(ctx) && b.eval(ctx),
            When::Or(a, b) => a.eval(ctx) || b.eval(ctx),
            When::Eq(k, v) => ctx.get_str(k) == *v,
            When::Ne(k, v) => ctx.get_str(k) != *v,
        }
    }

    /// Parse; returns an error message on malformed input.
    pub fn parse(src: &str) -> Result<When, String> {
        let toks = tokenize(src)?;
        if toks.is_empty() {
            return Ok(When::True);
        }
        let mut p = Parser { toks, i: 0 };
        let e = p.or()?;
        if p.i != p.toks.len() {
            return Err(format!("unexpected token in when clause: {src}"));
        }
        Ok(e)
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Not,
    And,
    Or,
    Eq,
    Ne,
    LParen,
    RParen,
}

fn tokenize(s: &str) -> Result<Vec<Tok>, String> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'(' => {
                out.push(Tok::LParen);
                i += 1;
            }
            b')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            b'&' if b.get(i + 1) == Some(&b'&') => {
                out.push(Tok::And);
                i += 2;
            }
            b'|' if b.get(i + 1) == Some(&b'|') => {
                out.push(Tok::Or);
                i += 2;
            }
            b'=' if b.get(i + 1) == Some(&b'=') => {
                out.push(Tok::Eq);
                i += if b.get(i + 2) == Some(&b'=') { 3 } else { 2 };
            }
            b'!' if b.get(i + 1) == Some(&b'=') => {
                out.push(Tok::Ne);
                i += if b.get(i + 2) == Some(&b'=') { 3 } else { 2 };
            }
            b'!' => {
                out.push(Tok::Not);
                i += 1;
            }
            b'\'' | b'"' => {
                let q = c;
                let start = i + 1;
                let mut j = start;
                while j < b.len() && b[j] != q {
                    j += 1;
                }
                out.push(Tok::Str(s[start..j.min(b.len())].to_string()));
                i = j + 1;
            }
            _ => {
                let start = i;
                while i < b.len()
                    && !matches!(b[i], b' ' | b'\t' | b'(' | b')' | b'&' | b'|' | b'=' | b'!')
                {
                    i += 1;
                }
                if start == i {
                    return Err(format!("bad character in when clause: {s}"));
                }
                out.push(Tok::Ident(s[start..i].to_string()));
            }
        }
    }
    Ok(out)
}

struct Parser {
    toks: Vec<Tok>,
    i: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.i)
    }
    fn or(&mut self) -> Result<When, String> {
        let mut l = self.and()?;
        while self.peek() == Some(&Tok::Or) {
            self.i += 1;
            let r = self.and()?;
            l = When::Or(Box::new(l), Box::new(r));
        }
        Ok(l)
    }
    fn and(&mut self) -> Result<When, String> {
        let mut l = self.unary()?;
        while self.peek() == Some(&Tok::And) {
            self.i += 1;
            let r = self.unary()?;
            l = When::And(Box::new(l), Box::new(r));
        }
        Ok(l)
    }
    fn unary(&mut self) -> Result<When, String> {
        if self.peek() == Some(&Tok::Not) {
            self.i += 1;
            let e = self.unary()?;
            return Ok(When::Not(Box::new(e)));
        }
        self.primary()
    }
    fn primary(&mut self) -> Result<When, String> {
        match self.toks.get(self.i).cloned() {
            Some(Tok::LParen) => {
                self.i += 1;
                let e = self.or()?;
                if self.peek() != Some(&Tok::RParen) {
                    return Err("missing ')' in when clause".into());
                }
                self.i += 1;
                Ok(e)
            }
            Some(Tok::Ident(id)) => {
                self.i += 1;
                match self.peek() {
                    Some(Tok::Eq) | Some(Tok::Ne) => {
                        let ne = self.peek() == Some(&Tok::Ne);
                        self.i += 1;
                        let v = match self.toks.get(self.i).cloned() {
                            Some(Tok::Ident(v)) | Some(Tok::Str(v)) => v,
                            _ => return Err("expected value after == / !=".into()),
                        };
                        self.i += 1;
                        Ok(if ne { When::Ne(id, v) } else { When::Eq(id, v) })
                    }
                    _ => Ok(match id.as_str() {
                        "true" => When::True,
                        "false" => When::False,
                        _ => When::Key(id),
                    }),
                }
            }
            _ => Err("expected identifier in when clause".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eval_basic() {
        let mut c = ContextKeys::new();
        c.set("editorTextFocus", true);
        c.set("findWidgetVisible", false);
        c.set_str("resourceLangId", "rust");
        let t = |s: &str| When::parse(s).unwrap().eval(&c);
        assert!(t("editorTextFocus"));
        assert!(!t("!editorTextFocus"));
        assert!(t("editorTextFocus && !findWidgetVisible"));
        assert!(t("findWidgetVisible || editorTextFocus"));
        assert!(!t("findWidgetVisible && editorTextFocus"));
        assert!(t("resourceLangId == rust"));
        assert!(t("resourceLangId == 'rust' && (editorTextFocus || unknown)"));
        assert!(t("resourceLangId != python"));
        assert!(t(""));
        assert!(!t("false"));
        assert!(t("!(a && b) && true"));
        assert!(When::parse("a && (b").is_err());
        assert!(When::parse("&& a").is_err());
    }

    #[test]
    fn precedence() {
        let mut c = ContextKeys::new();
        c.set("a", true);
        // a || b && c  ==  a || (b && c)
        assert!(When::parse("a || b && c").unwrap().eval(&c));
        assert!(!When::parse("(a || b) && c").unwrap().eval(&c));
    }
}

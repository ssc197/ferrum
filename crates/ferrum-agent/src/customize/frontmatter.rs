//! YAML frontmatter of skills (`SKILL.md`), slash commands and subagents: the `---` block at
//! the top of the file, read as `key: value` lines (quoted values, `|` / `>` blocks and
//! `- item` lists are understood), with diagnostics for the Problems panel (missing block,
//! unterminated block, a line that is not `key: value`, a repeated key, a missing or empty
//! required key).

use super::Diag;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frontmatter {
    /// (key, value, 1-based line).
    pub fields: Vec<(String, String, u32)>,
    /// The block exists.
    pub present: bool,
    /// Problems found while reading.
    pub problems: Vec<Diag>,
    /// The first non-empty body line (a description fallback).
    body_first: String,
    /// 1-based line where the body starts.
    pub body_line: u32,
}

impl Frontmatter {
    pub fn get(&self, k: &str) -> Option<&str> {
        self.fields.iter().find(|f| f.0 == k).map(|f| f.1.as_str())
    }

    pub fn first_line(&self) -> &str {
        &self.body_first
    }

    /// Problems, plus the `required` keys that are missing or empty.
    pub fn diagnostics(&self, required: &[&str]) -> Vec<Diag> {
        let mut v = self.problems.clone();
        if !self.present {
            if !required.is_empty() {
                v.push(Diag { line: 1, message: format!("missing frontmatter: start the file with a --- block that sets {}", required.join(" and ")), error: true });
            }
            return v;
        }
        for k in required {
            match self.fields.iter().find(|f| f.0 == *k) {
                None => v.push(Diag { line: 1, message: format!("frontmatter: `{k}` is missing"), error: true }),
                Some((_, val, line)) if val.trim().is_empty() => v.push(Diag { line: *line, message: format!("frontmatter: `{k}` is empty"), error: true }),
                _ => {}
            }
        }
        if let Some((_, n, line)) = self.fields.iter().find(|f| f.0 == "name")
            && !n.is_empty()
            && (n.len() > 64 || !n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
        {
            v.push(Diag { line: *line, message: "frontmatter: `name` should use lowercase letters, digits and hyphens (at most 64)".into(), error: false });
        }
        if let Some((_, d, line)) = self.fields.iter().find(|f| f.0 == "description")
            && d.chars().count() > 1024
        {
            v.push(Diag { line: *line, message: "frontmatter: `description` is longer than 1024 characters".into(), error: false });
        }
        v
    }
}

fn unquote(v: &str) -> Result<String, ()> {
    let v = v.trim();
    if let Some(r) = v.strip_prefix('"') {
        let inner = r.strip_suffix('"').ok_or(())?;
        return Ok(inner.replace("\\\"", "\"").replace("\\n", "\n").replace("\\\\", "\\"));
    }
    if let Some(r) = v.strip_prefix('\'') {
        let inner = r.strip_suffix('\'').ok_or(())?;
        return Ok(inner.replace("''", "'"));
    }
    // a plain scalar ends at ` #`
    Ok(v.split(" #").next().unwrap_or("").trim().to_string())
}

pub fn parse(text: &str) -> Frontmatter {
    let mut f = Frontmatter::default();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines: Vec<&str> = text.lines().collect();
    let body_from;
    if lines.first().map(|l| l.trim_end()) == Some("---") {
        f.present = true;
        let end = lines.iter().enumerate().skip(1).find(|(_, l)| l.trim_end() == "---" || l.trim_end() == "...").map(|(i, _)| i);
        let Some(end) = end else {
            f.problems.push(Diag { line: 1, message: "frontmatter: the --- block is not closed".into(), error: true });
            return f;
        };
        let mut i = 1;
        while i < end {
            let l = lines[i];
            let n = i as u32 + 1;
            i += 1;
            if l.trim().is_empty() || l.trim_start().starts_with('#') {
                continue;
            }
            if l.starts_with(' ') || l.starts_with('\t') || l.trim_start().starts_with("- ") {
                // a continuation that belongs to no key
                f.problems.push(Diag { line: n, message: "frontmatter: indented line outside a value".into(), error: true });
                continue;
            }
            let Some((k, v)) = l.split_once(':') else {
                f.problems.push(Diag { line: n, message: format!("frontmatter: not a `key: value` line: {}", l.chars().take(60).collect::<String>()), error: true });
                continue;
            };
            let k = k.trim().to_string();
            if k.is_empty() || k.contains(' ') {
                f.problems.push(Diag { line: n, message: format!("frontmatter: bad key `{k}`"), error: true });
                continue;
            }
            let v = v.trim();
            let mut value;
            if v == "|" || v == ">" || v == "|-" || v == ">-" || v.is_empty() {
                // block scalar or list / nested map: the indented lines that follow
                let mut parts = Vec::new();
                while i < end && (lines[i].starts_with(' ') || lines[i].starts_with('\t') || lines[i].trim().is_empty()) {
                    let t = lines[i].trim();
                    if !t.is_empty() {
                        parts.push(t.strip_prefix("- ").unwrap_or(t).to_string());
                    }
                    i += 1;
                }
                value = parts.join(if v.starts_with('|') { "\n" } else if v.is_empty() { ", " } else { " " });
            } else {
                value = match unquote(v) {
                    Ok(s) => s,
                    Err(()) => {
                        f.problems.push(Diag { line: n, message: format!("frontmatter: unterminated quote in `{k}`"), error: true });
                        continue;
                    }
                };
                if let Some(inner) = value.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
                    value = inner.split(',').map(|s| unquote(s).unwrap_or_default()).collect::<Vec<_>>().join(", ");
                }
            }
            if f.fields.iter().any(|x| x.0 == k) {
                f.problems.push(Diag { line: n, message: format!("frontmatter: `{k}` is set twice"), error: true });
                continue;
            }
            f.fields.push((k, value, n));
        }
        body_from = end + 1;
    } else {
        body_from = 0;
    }
    f.body_line = body_from as u32 + 1;
    f.body_first = lines.iter().skip(body_from).map(|l| l.trim()).find(|l| !l.is_empty()).unwrap_or("").trim_start_matches('#').trim().chars().take(200).collect();
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_fields_and_reports_problems() {
        let f = parse("---\nname: pdf-tools\ndescription: \"Fill PDF forms\"\ntools: [Read, Write]\nnotes: |\n  one\n  two\n---\n# Body\n");
        assert_eq!(f.get("name"), Some("pdf-tools"));
        assert_eq!(f.get("description"), Some("Fill PDF forms"));
        assert_eq!(f.get("tools"), Some("Read, Write"));
        assert_eq!(f.get("notes"), Some("one\ntwo"));
        assert!(f.diagnostics(&["name", "description"]).is_empty());
        assert_eq!(f.first_line(), "Body");

        let f = parse("# no block\ntext");
        let d = f.diagnostics(&["name", "description"]);
        assert!(d[0].message.contains("missing frontmatter") && d[0].error);
        assert!(parse("# no block").diagnostics(&[]).is_empty());

        let f = parse("---\nname: x\ndescription:\nthis is not yaml\nname: y\n---\n");
        let d = f.diagnostics(&["name", "description"]);
        let msgs: Vec<&str> = d.iter().map(|d| d.message.as_str()).collect();
        assert!(msgs.iter().any(|m| m.contains("not a `key: value`")), "{msgs:?}");
        assert!(msgs.iter().any(|m| m.contains("set twice")), "{msgs:?}");
        assert!(msgs.iter().any(|m| m.contains("`description` is empty")), "{msgs:?}");
        assert!(d.iter().find(|x| x.message.contains("not a")).unwrap().line == 4);

        assert!(parse("---\nname: x\n").diagnostics(&[])[0].message.contains("not closed"));
        assert!(parse("---\nname: \"x\n---\n").diagnostics(&[])[0].message.contains("unterminated"));
        assert!(!parse("---\nname: Bad Name\ndescription: d\n---\n").diagnostics(&["name"])[0].error);
    }
}

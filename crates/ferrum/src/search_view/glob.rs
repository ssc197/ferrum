//! Minimal glob matcher for the "files to include / exclude" fields when filtering results
//! that come from open buffers (disk results are filtered by ripgrep's override globs).
//! Supports `*`, `**`, `?`, `{a,b}` and gitignore-style semantics: a pattern without `/`
//! matches any path component, a pattern with `/` is anchored at the folder root, and a
//! match on a directory includes everything below it.

fn expand_braces(p: &str) -> Vec<String> {
    if let Some(open) = p.find('{')
        && let Some(close) = p[open..].find('}').map(|c| c + open)
    {
        let (pre, post) = (&p[..open], &p[close + 1..]);
        return p[open + 1..close]
            .split(',')
            .flat_map(|alt| expand_braces(&format!("{pre}{alt}{post}")))
            .collect();
    }
    vec![p.to_string()]
}

fn m(p: &[char], t: &[char]) -> bool {
    match p.first() {
        None => t.is_empty(),
        Some('*') => {
            if p.get(1) == Some(&'*') {
                let rest = if p.get(2) == Some(&'/') { &p[3..] } else { &p[2..] };
                (0..=t.len()).any(|i| m(rest, &t[i..]))
            } else {
                let mut i = 0;
                loop {
                    if m(&p[1..], &t[i..]) {
                        return true;
                    }
                    if i >= t.len() || t[i] == '/' {
                        return false;
                    }
                    i += 1;
                }
            }
        }
        Some('?') => !t.is_empty() && t[0] != '/' && m(&p[1..], &t[1..]),
        Some(c) => t.first() == Some(c) && m(&p[1..], &t[1..]),
    }
}

/// Does `rel` (a `/`-separated path relative to the root) match the glob `pat`?
pub fn matches(pat: &str, rel: &str) -> bool {
    let pat = pat.trim().trim_start_matches("./").trim_start_matches('/').trim_end_matches('/');
    if pat.is_empty() {
        return false;
    }
    let comps: Vec<&str> = rel.split('/').collect();
    for p in expand_braces(pat) {
        let pc: Vec<char> = p.chars().collect();
        if p.contains('/') {
            for n in 1..=comps.len() {
                let t: Vec<char> = comps[..n].join("/").chars().collect();
                if m(&pc, &t) {
                    return true;
                }
            }
        } else {
            for c in &comps {
                let t: Vec<char> = c.chars().collect();
                if m(&pc, &t) {
                    return true;
                }
            }
        }
    }
    false
}

/// Include (any must match, when non-empty) / exclude (none may match).
pub fn allowed(include: &[String], exclude: &[String], rel: &str) -> bool {
    (include.is_empty() || include.iter().any(|g| matches(g, rel))) && !exclude.iter().any(|g| matches(g, rel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(matches("*.rs", "src/a.rs"));
        assert!(!matches("*.rs", "src/a.txt"));
        assert!(matches("src", "src/deep/a.txt"));
        assert!(matches("src/**/*.rs", "src/x/y/a.rs"));
        assert!(!matches("src/*.rs", "src/x/a.rs"));
        assert!(matches("*.{rs,toml}", "Cargo.toml"));
        assert!(matches("node_modules", "a/node_modules/b.js"));
        assert!(allowed(&[], &["*.md".into()], "a.rs"));
        assert!(!allowed(&["*.rs".into()], &[], "a.md"));
    }
}

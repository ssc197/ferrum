//! A tiny glob matcher for path rules (sensitive paths, allowlists): `*` (within one
//! segment), `?`, `**` (any number of segments). A pattern without `/` matches the last
//! segment anywhere (like a `.gitignore` name rule); otherwise it is matched against the
//! whole `/`-separated relative path. Matching is case-insensitive when asked (Windows,
//! macOS default volumes) so `.ENV` cannot dodge `.env*`.

/// Does `path` (relative, `/`-separated) match `pattern`?
pub fn matches(pattern: &str, path: &str, case_insensitive: bool) -> bool {
    let fold = |s: &str| if case_insensitive { s.to_lowercase() } else { s.to_string() };
    let (pattern, path) = (fold(pattern.trim_start_matches("./")), fold(path));
    let pat_segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let path_segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if pat_segs.is_empty() {
        return false;
    }
    if !pattern.contains('/') {
        return path_segs.iter().any(|s| seg_match(pat_segs[0].as_bytes(), s.as_bytes()));
    }
    segs_match(&pat_segs, &path_segs)
}

fn segs_match(p: &[&str], s: &[&str]) -> bool {
    match p.first() {
        None => s.is_empty(),
        Some(&"**") => (0..=s.len()).any(|i| segs_match(&p[1..], &s[i..])),
        Some(first) => !s.is_empty() && seg_match(first.as_bytes(), s[0].as_bytes()) && segs_match(&p[1..], &s[1..]),
    }
}

fn seg_match(p: &[u8], s: &[u8]) -> bool {
    // iterative wildcard match with backtracking on the last `*`
    let (mut pi, mut si) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            pi += 1;
            mark = si;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn globs() {
        assert!(matches(".env*", "a/b/.env.local", false));
        assert!(matches(".env*", ".env", false));
        assert!(!matches(".env*", "a/env", false));
        assert!(matches("*.pem", "keys/server.pem", false));
        assert!(matches(".git/**", ".git/hooks/pre-commit", false));
        assert!(matches("**/.git/**", "sub/.git/config", false));
        assert!(matches("secrets/**", "secrets/a/b", false));
        assert!(!matches("secrets/**", "src/secrets", false));
        assert!(matches("src/*.rs", "src/main.rs", false));
        assert!(!matches("src/*.rs", "src/a/main.rs", false));
        assert!(matches("id_rsa*", "home/.ssh/id_rsa.pub", false));
        assert!(matches(".ENV*", ".env", true));
        assert!(!matches(".ENV*", ".env", false));
        assert!(matches("a?c", "x/abc", false));
    }
}

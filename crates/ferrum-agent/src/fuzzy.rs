//! Small fuzzy matcher for the command palette and pickers: case-insensitive
//! subsequence match with bonuses for word starts and contiguous runs. The Ferrum server
//! uses the same one for a remote window's `@` (`AgentPaths`, protocol 15), so a pick
//! orders the same on every host.

/// Score and matched byte indices of `query` in `text`, or None if not a subsequence.
pub fn fuzzy_match(query: &str, text: &str) -> Option<(i32, Vec<usize>)> {
    let q: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if q.is_empty() {
        return Some((0, Vec::new()));
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let lower: Vec<char> = chars
        .iter()
        .map(|(_, c)| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    // Prefer a contiguous substring match when one exists.
    let ql: String = q.iter().collect();
    let tl: String = lower.iter().collect();
    if let Some(pos) = tl.find(&ql) {
        let start_char = tl[..pos].chars().count();
        let idx: Vec<usize> = (start_char..start_char + q.len())
            .filter_map(|i| chars.get(i).map(|c| c.0))
            .collect();
        let word_start = start_char == 0
            || !chars[start_char - 1].1.is_alphanumeric()
            || (chars[start_char].1.is_uppercase() && chars[start_char - 1].1.is_lowercase());
        let score = 1000 - start_char as i32 + if word_start { 200 } else { 0 } - text.len() as i32 / 4;
        return Some((score, idx));
    }
    // Greedy subsequence, preferring word starts.
    let mut idx = Vec::with_capacity(q.len());
    let mut qi = 0;
    let mut score = 0i32;
    let mut prev: Option<usize> = None;
    for (i, &c) in lower.iter().enumerate() {
        if qi >= q.len() {
            break;
        }
        if c == q[qi] {
            let ws = i == 0
                || !chars[i - 1].1.is_alphanumeric()
                || (chars[i].1.is_uppercase() && chars[i - 1].1.is_lowercase());
            score += if ws { 30 } else { 5 };
            if prev == Some(i.wrapping_sub(1)) {
                score += 20;
            }
            prev = Some(i);
            idx.push(chars[i].0);
            qi += 1;
        }
    }
    if qi < q.len() {
        return None;
    }
    score -= text.len() as i32 / 4;
    Some((score, idx))
}

/// The best `limit` of `paths` for `query`: score, then the shorter path, then the path.
/// `more`: further paths matched. An empty query keeps them all (shortest first).
pub fn rank<'a>(paths: impl Iterator<Item = &'a str>, query: &str, limit: usize) -> (Vec<String>, bool) {
    let mut scored: Vec<(i32, &str)> = paths.filter_map(|p| fuzzy_match(query, p).map(|(s, _)| (s, p))).collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.len().cmp(&b.1.len())).then(a.1.cmp(b.1)));
    let more = scored.len() > limit;
    (scored.into_iter().take(limit).map(|(_, p)| p.to_string()).collect(), more)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_paths() {
        let paths = ["src/deep/maintain.rs", "README.md", "src/main.rs", "src/lib.rs"];
        let (r, more) = rank(paths.iter().copied(), "mainrs", 10);
        assert_eq!(r, vec!["src/main.rs".to_string(), "src/deep/maintain.rs".to_string()]);
        assert!(!more);
        let (r, more) = rank(paths.iter().copied(), "", 2);
        assert_eq!(r.len(), 2);
        assert!(more);
    }

    #[test]
    fn matches() {
        assert!(fuzzy_match("tgl term", "View: Toggle Terminal").is_some());
        assert!(fuzzy_match("xyz", "View: Toggle Terminal").is_none());
        let (a, _) = fuzzy_match("save", "File: Save").unwrap();
        let (b, _) = fuzzy_match("save", "File: Save All Files and stuff").unwrap();
        assert!(a > b);
        let (_, idx) = fuzzy_match("tt", "Toggle Terminal").unwrap();
        assert_eq!(idx.len(), 2);
        let (_, idx) = fuzzy_match("ür", "Ünïcode für").unwrap();
        assert_eq!(idx.len(), 2);
    }
}

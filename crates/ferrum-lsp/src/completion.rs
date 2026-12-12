//! Completion list helpers: fuzzy filtering and ordering.

use lsp_types::{CompletionItem, CompletionResponse};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FuzzyMatch {
    pub score: i32,
    /// Matched character indices (not bytes) into the text.
    pub positions: Vec<usize>,
}

fn is_word_start(prev: Option<char>, cur: char) -> bool {
    match prev {
        None => true,
        Some(p) => {
            !p.is_alphanumeric() || (p.is_lowercase() && cur.is_uppercase()) || (!p.is_ascii_digit() && cur.is_ascii_digit())
        }
    }
}

/// Case-insensitive subsequence match with bonuses for prefix, word starts,
/// consecutive runs and exact-case hits. `None` if `pattern` is not a subsequence.
/// An empty pattern matches with score 0.
pub fn fuzzy_match(pattern: &str, text: &str) -> Option<FuzzyMatch> {
    let pat: Vec<char> = pattern.chars().collect();
    if pat.is_empty() {
        return Some(FuzzyMatch { score: 0, positions: vec![] });
    }
    let txt: Vec<char> = text.chars().collect();
    let (n, m) = (pat.len(), txt.len());
    if n > m {
        return None;
    }
    let lower = |c: char| c.to_lowercase().next().unwrap_or(c);
    const NEG: i32 = i32::MIN / 2;
    let mut best = vec![vec![NEG; m]; n];
    let mut pred = vec![vec![usize::MAX; m]; n];
    for i in 0..n {
        // running max of best[i-1][k] + k  for k < j-1 (gap candidates)
        let mut run_val = NEG;
        let mut run_arg = usize::MAX;
        for j in i..m {
            if i > 0 && j >= 2 {
                let k = j - 2;
                if best[i - 1][k] > NEG && best[i - 1][k] + k as i32 > run_val {
                    run_val = best[i - 1][k] + k as i32;
                    run_arg = k;
                }
            }
            if lower(pat[i]) != lower(txt[j]) {
                continue;
            }
            let mut s = 1;
            if pat[i] == txt[j] {
                s += 1;
            }
            if is_word_start(if j == 0 { None } else { Some(txt[j - 1]) }, txt[j]) {
                s += 6;
            }
            if j == 0 {
                s += 8;
            }
            if i == 0 {
                best[i][j] = s - (j as i32).min(6) / 2;
                continue;
            }
            let mut cand = NEG;
            let mut arg = usize::MAX;
            if j >= 1 && best[i - 1][j - 1] > NEG {
                cand = best[i - 1][j - 1] + 5; // consecutive bonus
                arg = j - 1;
            }
            if run_arg != usize::MAX {
                let v = run_val - (j as i32 - 1);
                if v > cand {
                    cand = v;
                    arg = run_arg;
                }
            }
            if cand > NEG {
                best[i][j] = cand + s;
                pred[i][j] = arg;
            }
        }
    }
    let (mut j, mut score) = (usize::MAX, NEG);
    for (jj, &v) in best[n - 1].iter().enumerate() {
        if v > score {
            score = v;
            j = jj;
        }
    }
    if score <= NEG {
        return None;
    }
    let mut positions = vec![0; n];
    for i in (0..n).rev() {
        positions[i] = j;
        if i > 0 {
            j = pred[i][j];
        }
    }
    Some(FuzzyMatch { score, positions })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankedCompletion {
    /// Index into the input slice.
    pub index: usize,
    pub score: i32,
    /// Matched char indices in the item's label (for highlighting); may be empty.
    pub match_positions: Vec<usize>,
}

/// Filter `items` by `prefix` (the word typed so far) and order them:
/// matching `preselect` items first, then by fuzzy score (desc), `sortText`
/// (falling back to label) and label.
pub fn rank_completions(items: &[CompletionItem], prefix: &str) -> Vec<RankedCompletion> {
    let mut out: Vec<(RankedCompletion, bool)> = items
        .iter()
        .enumerate()
        .filter_map(|(index, it)| {
            let filter = it.filter_text.as_deref().unwrap_or(&it.label);
            let m = fuzzy_match(prefix, filter)?;
            let positions = if it.filter_text.is_none() {
                m.positions
            } else {
                fuzzy_match(prefix, &it.label).map(|x| x.positions).unwrap_or_default()
            };
            Some((
                RankedCompletion { index, score: m.score, match_positions: positions },
                it.preselect == Some(true),
            ))
        })
        .collect();
    out.sort_by(|(a, pa), (b, pb)| {
        let (ia, ib) = (&items[a.index], &items[b.index]);
        pb.cmp(pa)
            .then(b.score.cmp(&a.score))
            .then_with(|| {
                ia.sort_text.as_deref().unwrap_or(&ia.label).cmp(ib.sort_text.as_deref().unwrap_or(&ib.label))
            })
            .then_with(|| ia.label.cmp(&ib.label))
            .then(a.index.cmp(&b.index))
    });
    out.into_iter().map(|(r, _)| r).collect()
}

/// Flatten a completion response into `(items, is_incomplete)`.
pub fn completion_items(resp: CompletionResponse) -> (Vec<CompletionItem>, bool) {
    match resp {
        CompletionResponse::Array(v) => (v, false),
        CompletionResponse::List(l) => (l.items, l.is_incomplete),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str) -> CompletionItem {
        CompletionItem { label: label.into(), ..Default::default() }
    }

    #[test]
    fn subsequence_required() {
        assert!(fuzzy_match("abc", "aXbXc").is_some());
        assert!(fuzzy_match("abc", "acb").is_none());
        assert!(fuzzy_match("abcd", "abc").is_none());
        assert_eq!(fuzzy_match("", "x").unwrap().score, 0);
    }

    #[test]
    fn positions_and_case_insensitive() {
        let m = fuzzy_match("gc", "getCount").unwrap();
        assert_eq!(m.positions, vec![0, 3]);
        assert!(fuzzy_match("GETC", "getCount").is_some());
    }

    #[test]
    fn prefix_beats_scattered() {
        let a = fuzzy_match("for", "format").unwrap().score;
        let b = fuzzy_match("for", "xxfxoxr").unwrap().score;
        assert!(a > b);
        let c = fuzzy_match("fb", "fooBar").unwrap().score;
        let d = fuzzy_match("fb", "afxbx").unwrap().score;
        assert!(c > d);
    }

    #[test]
    fn ranking_and_filtering() {
        let items = vec![item("println"), item("print"), item("xprint"), item("zzz")];
        let r = rank_completions(&items, "print");
        let labels: Vec<_> = r.iter().map(|x| items[x.index].label.as_str()).collect();
        assert_eq!(labels[0], "print");
        assert!(labels.contains(&"println") && labels.contains(&"xprint"));
        assert!(!labels.contains(&"zzz"));
    }

    #[test]
    fn empty_prefix_uses_sort_text() {
        let mut a = item("alpha");
        a.sort_text = Some("2".into());
        let mut b = item("beta");
        b.sort_text = Some("1".into());
        let items = vec![a, b];
        let r = rank_completions(&items, "");
        assert_eq!(r.iter().map(|x| x.index).collect::<Vec<_>>(), vec![1, 0]);
    }

    #[test]
    fn preselect_wins_and_filter_text_used() {
        let mut a = item("aaa");
        a.preselect = Some(true);
        let mut b = item("display");
        b.filter_text = Some("zulu".into());
        let items = vec![item("a"), a, b];
        let r = rank_completions(&items, "a");
        assert_eq!(r[0].index, 1);
        assert!(!r.iter().any(|x| x.index == 2));
        let r = rank_completions(&items, "zul");
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].index, 2);
    }
}

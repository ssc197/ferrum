//! Settings search: case-insensitive over key, title, description and
//! enum values; every whitespace-separated word must match; a key match ranks above a
//! title match, which ranks above a description match. `@modified` lists the modified settings of the scope, `@id:<key>`
//! one setting. It runs over the static schema on the UI thread: no index, no timer.

use ferrum_workspace::settings_schema::SettingDef;

/// What a query asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Query {
    All,
    Modified,
    Id(String),
    Words(Vec<String>),
}

pub fn parse(q: &str) -> Query {
    let q = q.trim();
    if q.is_empty() {
        return Query::All;
    }
    if q == "@modified" {
        return Query::Modified;
    }
    if let Some(id) = q.strip_prefix("@id:") {
        return Query::Id(id.trim().to_string());
    }
    Query::Words(q.split_whitespace().map(str::to_lowercase).collect())
}

/// The rank of `def` for `words` (0: no match; 3 every word in the key, 2 in the title,
/// 1 somewhere in the description or the enum values).
pub fn rank(def: &SettingDef, words: &[String]) -> u8 {
    let key = def.key.to_lowercase();
    let title = def.display_title().to_lowercase();
    let mut rest = def.description.to_lowercase();
    for (v, d) in def.choices() {
        rest.push(' ');
        rest.push_str(&v.to_lowercase());
        rest.push(' ');
        rest.push_str(&d.to_lowercase());
    }
    let mut worst = 3u8;
    for w in words {
        let r = if key.contains(w.as_str()) {
            3
        } else if title.contains(w.as_str()) {
            2
        } else if rest.contains(w.as_str()) {
            1
        } else {
            return 0;
        };
        worst = worst.min(r);
    }
    worst
}

/// The defs of `defs` matching `q` in result order (`modified(key)` answers `@modified`).
pub fn filter(defs: &[&'static SettingDef], q: &Query, modified: impl Fn(&str) -> bool) -> Vec<&'static SettingDef> {
    match q {
        Query::All => defs.to_vec(),
        Query::Modified => defs.iter().copied().filter(|d| modified(d.key)).collect(),
        Query::Id(id) => defs.iter().copied().filter(|d| d.key == id).collect(),
        Query::Words(w) => {
            let mut hits: Vec<(u8, usize, &'static SettingDef)> = defs.iter().enumerate().filter_map(|(i, d)| Some((rank(d, w), i, *d)).filter(|x| x.0 > 0)).collect();
            hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            hits.into_iter().map(|h| h.2).collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_workspace::settings_schema::SCHEMA;

    fn all() -> Vec<&'static SettingDef> {
        SCHEMA.iter().collect()
    }

    #[test]
    fn every_word_must_match_and_key_matches_rank_first() {
        let r: Vec<&str> = filter(&all(), &parse("Minimap"), |_| false).iter().map(|d| d.key).collect();
        assert!(r.iter().all(|k| k.contains("minimap")), "{r:?}");
        assert_eq!(r.len(), 7);
        let r: Vec<&str> = filter(&all(), &parse("minimap side"), |_| false).iter().map(|d| d.key).collect();
        assert_eq!(r, ["editor.minimap.side", "editor.minimap.enabled"], "key match, then description match");
        // "Save" is in keys (files.autoSave...) and in descriptions; key matches come first.
        let r: Vec<&str> = filter(&all(), &parse("save"), |_| false).iter().map(|d| d.key).collect();
        let first_desc_only = r.iter().position(|k| !k.to_lowercase().contains("save")).unwrap_or(r.len());
        assert!(r[..first_desc_only].iter().all(|k| k.to_lowercase().contains("save")), "{r:?}");
        assert!(r.contains(&"ferrum.journal.enabled"), "matched in its description (\"unsaved\"): {r:?}");
    }

    #[test]
    fn enum_values_are_searched() {
        let r: Vec<&str> = filter(&all(), &parse("afterDelay"), |_| false).iter().map(|d| d.key).collect();
        // The enum value of files.autoSave; Auto Save Delay names it in its description.
        assert_eq!(r, ["files.autoSave", "files.autoSaveDelay"]);
    }

    #[test]
    fn modified_and_id() {
        let r: Vec<&str> = filter(&all(), &parse("@modified"), |k| k == "editor.tabSize").iter().map(|d| d.key).collect();
        assert_eq!(r, ["editor.tabSize"]);
        let r: Vec<&str> = filter(&all(), &parse("@id:files.autoSave"), |_| false).iter().map(|d| d.key).collect();
        assert_eq!(r, ["files.autoSave"]);
        assert_eq!(parse("  "), Query::All);
    }
}

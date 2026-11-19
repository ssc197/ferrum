//! Replace helpers: through an open buffer (undoable, nothing clobbered) or on disk (worker).

use crate::docs::DocId;
use ferrum_text::{Buffer, Finder, SearchOptions, TextEdit};
use ferrum_workspace::search::{FileStamp, SearchQuery, replace_in_files};
use std::path::PathBuf;

/// What a file's results were computed from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultStamp {
    /// An open document's text at this buffer version.
    Doc { id: DocId, version: u64 },
    /// The file on disk (modification time + length) when it was searched.
    Disk(Option<FileStamp>),
    /// A file inside WSL as the server reported it when it was searched.
    Remote(Option<ferrum_remote::DiskStamp>),
}

/// One match to replace: 1-based line and the byte offset of the match start within that
/// line (`None`: the first match on the line). Other matches on the line are left alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub line: u64,
    pub start: Option<usize>,
}

/// A [`Target`] plus the text the search saw at the match: replacing refuses a range that
/// no longer holds exactly that text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expect {
    pub target: Target,
    pub text: Option<String>,
}

#[derive(Clone, Debug)]
pub struct FileJob {
    pub path: crate::host::HostPath,
    /// `None` = every match in the file.
    pub targets: Option<Vec<Expect>>,
    pub stamp: ResultStamp,
}

pub fn options(q: &SearchQuery) -> SearchOptions {
    SearchOptions { case_sensitive: q.case_sensitive, whole_word: q.whole_word, regex: q.regex }
}

/// Apply the replacement to `buf` as one undo step. Returns the applied edits and how many
/// targets were refused because the text at their range was not what the search saw.
pub fn replace_in_buffer(buf: &mut Buffer, q: &SearchQuery, replacement: &str, targets: Option<&[Expect]>) -> Result<(Vec<TextEdit>, usize), String> {
    let (edits, refused) = plan_replace(buf, q, replacement, targets)?;
    if edits.is_empty() {
        return Ok((Vec::new(), refused));
    }
    buf.break_undo_group();
    let applied = buf.edit(&edits);
    buf.break_undo_group();
    Ok((applied, refused))
}

/// The replacements (original coordinates) [`replace_in_buffer`] would make, plus the
/// number of refused targets; open documents apply them through `Workbench::apply_edits`.
/// A target is replaced only at exactly its recorded range and only when that range still
/// holds exactly the recorded text and still is a match of the query.
#[allow(clippy::type_complexity)]
pub fn plan_replace(buf: &Buffer, q: &SearchQuery, replacement: &str, targets: Option<&[Expect]>) -> Result<(Vec<(std::ops::Range<usize>, String)>, usize), String> {
    let finder = Finder::new(&q.pattern, options(q)).map_err(|e| e.to_string())?;
    let mut refused = 0;
    let edits: Vec<(std::ops::Range<usize>, String)> = match targets {
        None => {
            let all = finder.find_all(buf);
            all.into_iter()
                .filter_map(|r| finder.expand_replacement(buf, r.clone(), replacement).map(|t| (r, t)))
                .collect()
        }
        Some(ts) => {
            let mut v: Vec<(std::ops::Range<usize>, String)> = Vec::new();
            for e in ts {
                let t = &e.target;
                if t.line == 0 || t.line as u32 - 1 > buf.max_row() {
                    refused += 1;
                    continue;
                }
                let row = t.line as u32 - 1;
                let ls = buf.line_start(row);
                let ms = finder.find_in_range(buf, ls..buf.line_end(row));
                let hit = match t.start {
                    Some(st) => ms.iter().find(|r| r.start - ls == st),
                    None => ms.first(),
                };
                let Some(r) = hit else {
                    refused += 1;
                    continue;
                };
                if let Some(want) = &e.text
                    && buf.slice(r.clone()) != want.as_str()
                {
                    refused += 1;
                    continue;
                }
                match finder.expand_replacement(buf, r.clone(), replacement) {
                    Some(text) => v.push((r.clone(), text)),
                    None => refused += 1,
                }
            }
            v
        }
    };
    Ok((edits, refused))
}

/// Blocking: replace in LOCAL files that are not open in the editor (remote files are
/// rewritten by the server; they never reach this).
pub fn replace_on_disk(q: &SearchQuery, replacement: &str, jobs: &[FileJob]) -> Vec<(crate::host::HostPath, Result<usize, String>)> {
    jobs.iter()
        .filter_map(|j| Some((j, j.path.as_local()?.to_path_buf())))
        .map(|(j, path)| {
            let j = LocalJob { path, targets: j.targets.clone(), stamp: j.stamp };
            // The file must still be what was searched (cheap stat; no read).
            if let ResultStamp::Disk(Some(want)) = j.stamp
                && FileStamp::of(&j.path) != Some(want)
            {
                return (crate::host::HostPath::Local(j.path.clone()), Err("file changed since the search".to_string()));
            }
            let r = match &j.targets {
                None => replace_in_files(q, replacement, std::slice::from_ref(&j.path))
                    .into_iter()
                    .next()
                    .map(|o| o.result)
                    .unwrap_or(Ok(0)),
                Some(ts) => Buffer::from_file(&j.path).map_err(|e| e.to_string()).and_then(|mut b| {
                    let (applied, refused) = replace_in_buffer(&mut b, q, replacement, Some(ts))?;
                    if refused > 0 {
                        return Err(format!("{refused} match(es) changed since the search; nothing was replaced"));
                    }
                    let n = applied.len();
                    if n > 0 {
                        b.save().map_err(|e| e.to_string())?;
                    }
                    Ok(n)
                }),
            };
            (crate::host::HostPath::Local(j.path.clone()), r)
        })
        .collect()
}

struct LocalJob {
    path: PathBuf,
    targets: Option<Vec<Expect>>,
    stamp: ResultStamp,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(p: &str) -> SearchQuery {
        SearchQuery { pattern: p.into(), ..Default::default() }
    }

    #[test]
    fn targeted_replace_touches_only_that_match_in_a_buffer() {
        let mut b = Buffer::from_str("foo foo foo\nfoo\n");
        let t = [Expect { target: Target { line: 1, start: Some(4) }, text: Some("foo".into()) }];
        let n = replace_in_buffer(&mut b, &q("foo"), "X", Some(&t)).unwrap().0.len();
        assert_eq!(n, 1);
        assert_eq!(b.text(), "foo X foo\nfoo\n");
    }

    #[test]
    fn targeted_replace_touches_only_that_match_on_disk() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.txt");
        std::fs::write(&p, "foo foo foo\nfoo\n").unwrap();
        let job = FileJob {
            path: crate::host::HostPath::Local(p.clone()),
            targets: Some(vec![Expect { target: Target { line: 1, start: Some(8) }, text: Some("foo".into()) }]),
            stamp: ResultStamp::Disk(FileStamp::of(&p)),
        };
        let r = replace_on_disk(&q("foo"), "X", &[job]);
        assert_eq!(r[0].1, Ok(1));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "foo foo X\nfoo\n");
    }

    #[test]
    fn a_target_whose_text_changed_is_refused() {
        // A line was inserted above: the recorded (line 1, start 4) now holds other text.
        let mut b = Buffer::from_str("new\nfoo foo\n");
        let t = [Expect { target: Target { line: 1, start: Some(4) }, text: Some("foo".into()) }];
        let (applied, refused) = replace_in_buffer(&mut b, &q("foo"), "X", Some(&t)).unwrap();
        assert!(applied.is_empty());
        assert_eq!(refused, 1);
        assert_eq!(b.text(), "new\nfoo foo\n");
    }

    #[test]
    fn a_disk_file_changed_after_the_search_is_not_rewritten() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.txt");
        std::fs::write(&p, "foo\n").unwrap();
        let stamp = ResultStamp::Disk(FileStamp::of(&p));
        std::fs::write(&p, "foo bar longer\n").unwrap(); // length differs: stamp is stale
        let job = FileJob { path: crate::host::HostPath::Local(p.clone()), targets: None, stamp };
        let r = replace_on_disk(&q("foo"), "X", &[job]);
        assert!(r[0].1.is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "foo bar longer\n");
    }
}

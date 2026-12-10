//! Project-wide text search (ripgrep libraries) and replace.

use crate::Waker;
use crossbeam_channel::{Receiver, Sender, unbounded};
use grep_matcher::{Captures, Matcher};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};
use ignore::overrides::OverrideBuilder;
use ignore::{WalkBuilder, WalkState};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_LINE_BYTES: usize = 300;
const LEAD_CONTEXT: usize = 40;

#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub pattern: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    /// Glob patterns a file must match (empty = everything).
    pub include_globs: Vec<String>,
    /// Glob patterns to skip.
    pub exclude_globs: Vec<String>,
    /// Stop after this many matching lines (default 10 000).
    pub max_results: usize,
}

impl Default for SearchQuery {
    fn default() -> Self {
        SearchQuery {
            pattern: String::new(),
            regex: false,
            case_sensitive: false,
            whole_word: false,
            include_globs: vec![],
            exclude_globs: vec![],
            max_results: 10_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineMatch {
    /// 1-based.
    pub line_number: u64,
    /// The line without its terminator, truncated around the first match when long.
    pub line_text: String,
    /// Byte ranges into `line_text`.
    pub ranges: Vec<Range<usize>>,
    /// Byte offset of `line_text` within the full line (non-zero only when a long line
    /// was truncated at its start); `offset + range.start` is the match start in the line.
    pub offset: usize,
}

/// Modification time + length of a file: the identity a result is tied to, so a later
/// replace can tell the file changed since it was searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub mtime: Option<std::time::SystemTime>,
    pub len: u64,
}

impl FileStamp {
    pub fn of(path: &Path) -> Option<FileStamp> {
        let m = std::fs::metadata(path).ok()?;
        Some(FileStamp { mtime: m.modified().ok(), len: m.len() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMatches {
    pub path: PathBuf,
    pub matches: Vec<LineMatch>,
    /// Taken just BEFORE the file was read (a change after it makes the stamp stale, never
    /// falsely fresh). `None` for results computed from memory.
    pub stamp: Option<FileStamp>,
}

/// Cut a long line to the display window around its first match (the same rule the disk
/// search applies): returns the text, the ranges remapped into it (matches outside the
/// window are dropped) and the byte offset of the text within the line. Char-boundary
/// safe.
pub fn truncate_match_line(text: &str, ranges: &[Range<usize>]) -> (String, Vec<Range<usize>>, usize) {
    truncate_text(text, ranges)
}

#[derive(Debug, Clone)]
pub enum SearchEvent {
    Files(Vec<FileMatches>),
    Done { total_matches: usize, files_with_matches: usize, truncated: bool, cancelled: bool },
    Error(String),
}

pub struct SearchHandle {
    rx: Receiver<SearchEvent>,
    cancel: Arc<AtomicBool>,
    finished: bool,
}

impl SearchHandle {
    /// Drain everything available now.
    pub fn poll(&mut self) -> Vec<SearchEvent> {
        let mut v = Vec::new();
        while let Ok(e) = self.rx.try_recv() {
            if matches!(e, SearchEvent::Done { .. } | SearchEvent::Error(_)) {
                self.finished = true;
            }
            v.push(e);
        }
        v
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// True once `Done`/`Error` has been returned by `poll`.
    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

impl Drop for SearchHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn build_matcher(q: &SearchQuery) -> Result<RegexMatcher, String> {
    if q.pattern.is_empty() {
        return Err("empty search pattern".into());
    }
    let pat = if q.regex { q.pattern.clone() } else { regex::escape(&q.pattern) };
    RegexMatcherBuilder::new()
        .case_insensitive(!q.case_sensitive)
        .word(q.whole_word)
        .line_terminator(Some(b'\n'))
        .build(&pat)
        .map_err(|e| e.to_string())
}

/// Lossy UTF-8 copy of `raw` plus the ranges remapped from raw byte offsets
/// into offsets of the lossy copy (each invalid byte sequence becomes the
/// 3-byte U+FFFD). A range edge falling inside an invalid sequence snaps
/// outwards (start down, end up) so every emitted range is a valid char-boundary
/// range of the returned string.
fn lossy_with_ranges(raw: &[u8], ranges: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    if let Ok(s) = std::str::from_utf8(raw) {
        return (s.to_string(), ranges.to_vec());
    }
    // (raw_start, raw_len, lossy_start, lossy_len, is_valid)
    let mut segs: Vec<(usize, usize, usize, usize, bool)> = Vec::new();
    let mut text = String::with_capacity(raw.len() + 8);
    let mut raw_pos = 0usize;
    for chunk in raw.utf8_chunks() {
        let v = chunk.valid();
        if !v.is_empty() {
            segs.push((raw_pos, v.len(), text.len(), v.len(), true));
            text.push_str(v);
            raw_pos += v.len();
        }
        let inv = chunk.invalid();
        if !inv.is_empty() {
            segs.push((raw_pos, inv.len(), text.len(), '\u{FFFD}'.len_utf8(), false));
            text.push('\u{FFFD}');
            raw_pos += inv.len();
        }
    }
    let map = |o: usize, is_end: bool| -> usize {
        // Last segment starting at or before `o`.
        let i = segs.partition_point(|s| s.0 <= o);
        if i == 0 {
            return 0;
        }
        let (rs, rl, ls, ll, valid) = segs[i - 1];
        if o >= rs + rl {
            return ls + ll; // past the end
        }
        if valid {
            ls + (o - rs)
        } else if is_end && o > rs {
            ls + ll
        } else {
            ls
        }
    };
    let out = ranges.iter().map(|r| map(r.start, false)..map(r.end, true)).collect();
    (text, out)
}

fn truncate_line(line: &[u8], ranges: &[Range<usize>]) -> (String, Vec<Range<usize>>, usize) {
    let (full, ranges) = lossy_with_ranges(line, ranges);
    let text = full.trim_end_matches(['\n', '\r']);
    let ranges: Vec<Range<usize>> =
        ranges.into_iter().map(|r| r.start.min(text.len())..r.end.min(text.len())).collect();
    let (text, out, offset) = truncate_text(text, &ranges);
    debug_assert!(
        out.iter().all(|r| r.start <= r.end
            && r.end <= text.len()
            && text.is_char_boundary(r.start)
            && text.is_char_boundary(r.end)),
        "match ranges must be char-boundary ranges into line_text"
    );
    (text, out, offset)
}

fn truncate_text(text: &str, ranges: &[Range<usize>]) -> (String, Vec<Range<usize>>, usize) {
    if text.len() <= MAX_LINE_BYTES {
        return (text.to_string(), ranges.to_vec(), 0);
    }
    let first = ranges.first().map(|r| r.start).unwrap_or(0);
    let mut start = first.saturating_sub(LEAD_CONTEXT);
    if first <= MAX_LINE_BYTES - LEAD_CONTEXT {
        start = 0;
    }
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    let mut end = (start + MAX_LINE_BYTES).min(text.len());
    while end > start && !text.is_char_boundary(end) {
        end -= 1;
    }
    let out: Vec<Range<usize>> = ranges
        .iter()
        .filter(|r| r.start >= start && r.start < end)
        .map(|r| (r.start - start)..(r.end.min(end) - start))
        .collect();
    (text[start..end].to_string(), out, start)
}

struct Collector<'a> {
    matcher: &'a RegexMatcher,
    out: Vec<LineMatch>,
    cancel: &'a AtomicBool,
    total: &'a AtomicUsize,
    cap: usize,
    capped: &'a AtomicBool,
}

impl Sink for Collector<'_> {
    type Error = std::io::Error;

    fn matched(&mut self, _s: &Searcher, m: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        if self.cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        if self.total.fetch_add(1, Ordering::SeqCst) >= self.cap {
            self.capped.store(true, Ordering::SeqCst);
            return Ok(false);
        }
        let line = m.bytes();
        let body = line.strip_suffix(b"\n").unwrap_or(line);
        let body = body.strip_suffix(b"\r").unwrap_or(body);
        let mut ranges = Vec::new();
        let _ = self.matcher.find_iter(body, |mm| {
            ranges.push(mm.start()..mm.end());
            true
        });
        // `ranges` are raw-byte offsets; `truncate_line` remaps them onto the
        // lossy UTF-8 copy so they are valid char boundaries of `line_text`.
        let (line_text, ranges, offset) = truncate_line(body, &ranges);
        self.out.push(LineMatch { line_number: m.line_number().unwrap_or(0), line_text, ranges, offset });
        Ok(true)
    }
}

pub struct Search;

impl Search {
    /// Start a background search. Invalid patterns yield `SearchEvent::Error`.
    pub fn start(root: PathBuf, query: SearchQuery, waker: Waker) -> SearchHandle {
        Search::start_filtered(root, query, None, waker)
    }

    /// [`Search::start`] where `deny` says which entries are never entered or read (a
    /// collaboration guest's search: the host's exclusions). An entry it denies


    /// is skipped before it is opened, whatever the query's include globs say.
    pub fn start_filtered(root: PathBuf, query: SearchQuery, deny: Option<EntryFilter>, waker: Waker) -> SearchHandle {
        let (tx, rx) = unbounded();
        let cancel = Arc::new(AtomicBool::new(false));
        let handle = SearchHandle { rx, cancel: cancel.clone(), finished: false };
        let c2 = cancel.clone();
        let tx2 = tx.clone();
        let w2 = waker.clone();
        let spawned = std::thread::Builder::new().name("ferrum-search".into()).spawn(move || {
            run_search(root, query, deny, tx, c2, waker);
        });
        if let Err(e) = spawned {
            let _ = tx2.send(SearchEvent::Error(e.to_string()));
            w2();
        }
        handle
    }
}

struct Batcher {
    tx: Sender<SearchEvent>,
    waker: Waker,
    pending: Vec<FileMatches>,
    last: Instant,
}

impl Batcher {
    fn flush(&mut self) {
        if !self.pending.is_empty() {
            let _ = self.tx.send(SearchEvent::Files(std::mem::take(&mut self.pending)));
            (self.waker)();
        }
        self.last = Instant::now();
    }
    fn add(&mut self, f: FileMatches) {
        self.pending.push(f);
        if self.pending.len() >= 32 || self.last.elapsed() > Duration::from_millis(50) {
            self.flush();
        }
    }
}
impl Drop for Batcher {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Says whether a walked path must be skipped (see [`Search::start_filtered`]).
pub type EntryFilter = Arc<dyn Fn(&std::path::Path) -> bool + Send + Sync>;

fn run_search(root: PathBuf, q: SearchQuery, deny: Option<EntryFilter>, tx: Sender<SearchEvent>, cancel: Arc<AtomicBool>, waker: Waker) {
    let fail = |msg: String| {
        let _ = tx.send(SearchEvent::Error(msg));
        waker();
    };
    let matcher = match build_matcher(&q) {
        Ok(m) => m,
        Err(e) => return fail(e),
    };
    let mut wb = WalkBuilder::new(&root);
    wb.hidden(false)
        .require_git(false)
        .filter_entry(move |e| e.file_name() != ".git" && crate::safe_read::ignore_entry_ok(e) && !deny.as_ref().is_some_and(|d| d(e.path())))
        .threads(std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4));
    crate::safe_read::guard_walk(&mut wb, &root, &root);
    if !q.include_globs.is_empty() || !q.exclude_globs.is_empty() {
        let mut ob = OverrideBuilder::new(&root);
        for g in &q.include_globs {
            if let Err(e) = ob.add(g) {
                return fail(format!("bad include glob {g:?}: {e}"));
            }
        }
        for g in &q.exclude_globs {
            if let Err(e) = ob.add(&format!("!{g}")) {
                return fail(format!("bad exclude glob {g:?}: {e}"));
            }
        }
        match ob.build() {
            Ok(o) => {
                wb.overrides(o);
            }
            Err(e) => return fail(e.to_string()),
        }
    }
    let total = Arc::new(AtomicUsize::new(0));
    let files = Arc::new(AtomicUsize::new(0));
    let capped = Arc::new(AtomicBool::new(false));
    let cap = q.max_results;
    wb.build_parallel().run(|| {
        let mut searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(0))
            .line_number(true)
            .build();
        let matcher = matcher.clone();
        let (cancel, total, files, capped) = (cancel.clone(), total.clone(), files.clone(), capped.clone());
        let mut batcher = Batcher { tx: tx.clone(), waker: waker.clone(), pending: vec![], last: Instant::now() };
        Box::new(move |res| {
            if cancel.load(Ordering::Relaxed) || capped.load(Ordering::Relaxed) {
                return WalkState::Quit;
            }
            let Ok(ent) = res else { return WalkState::Continue };
            if !ent.file_type().is_some_and(|t| t.is_file()) {
                return WalkState::Continue;
            }
            let stamp = FileStamp::of(ent.path());
            let mut sink = Collector { matcher: &matcher, out: vec![], cancel: &cancel, total: &total, cap, capped: &capped };
            if let Err(e) = searcher.search_path(&matcher, ent.path(), &mut sink) {
                log::debug!("search {}: {e}", ent.path().display());
            }
            if !sink.out.is_empty() {
                files.fetch_add(1, Ordering::SeqCst);
                batcher.add(FileMatches { path: ent.path().to_path_buf(), matches: sink.out, stamp });
            }
            WalkState::Continue
        })
    });
    let _ = tx.send(SearchEvent::Done {
        total_matches: total.load(Ordering::SeqCst).min(cap),
        files_with_matches: files.load(Ordering::SeqCst),
        truncated: capped.load(Ordering::SeqCst),
        cancelled: cancel.load(Ordering::SeqCst),
    });
    waker();
}

#[derive(Debug, Clone)]
pub struct ReplaceOutcome {
    pub path: PathBuf,
    /// Number of replacements made, or an error message.
    pub result: Result<usize, String>,
}

fn replace_in_text(
    matcher: &RegexMatcher,
    text: &str,
    replacement: &str,
    expand: bool,
) -> Result<(String, usize), String> {
    let mut out = String::with_capacity(text.len());
    let mut count = 0usize;
    let mut caps = matcher.new_captures().map_err(|e| e.to_string())?;
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        let body = body.strip_suffix('\r').unwrap_or(body);
        let term = &line[body.len()..];
        let mut dst: Vec<u8> = Vec::new();
        let hay = body.as_bytes();
        let mut n = 0usize;
        matcher
            .replace_with_captures(hay, &mut caps, &mut dst, |c, d| {
                n += 1;
                if expand {
                    c.interpolate(|name| matcher.capture_index(name), hay, replacement.as_bytes(), d);
                } else {
                    d.extend_from_slice(replacement.as_bytes());
                }
                true
            })
            .map_err(|e| e.to_string())?;
        if n > 0 {
            count += n;
            out.push_str(&String::from_utf8_lossy(&dst));
        } else {
            out.push_str(body);
        }
        out.push_str(term);
    }
    Ok((out, count))
}

/// Apply `replacement` (with `$1`/`${name}` captures when `query.regex`) to the
/// given files. Blocking; run it on a worker thread. Files are only rewritten
/// when something changed; non-UTF-8 files are reported as errors.
pub fn replace_in_files(query: &SearchQuery, replacement: &str, files: &[PathBuf]) -> Vec<ReplaceOutcome> {
    let matcher = match build_matcher(query) {
        Ok(m) => m,
        Err(e) => {
            return files.iter().map(|p| ReplaceOutcome { path: p.clone(), result: Err(e.clone()) }).collect();
        }
    };
    files
        .iter()
        .map(|p| ReplaceOutcome { path: p.clone(), result: replace_one(&matcher, p, replacement, query.regex) })
        .collect()
}

/// Largest file a replace rewrites (read whole into memory).
const REPLACE_MAX_BYTES: u64 = 256 * 1024 * 1024;

fn replace_one(matcher: &RegexMatcher, path: &Path, replacement: &str, expand: bool) -> Result<usize, String> {
    let policy = crate::safe_read::ReadPolicy { max_bytes: REPLACE_MAX_BYTES, symlinks: crate::safe_read::Symlinks::Follow };
    let bytes = crate::safe_read::read_file(path, &policy).map_err(|e| e.to_string())?;
    let text = String::from_utf8(bytes).map_err(|_| "file is not valid UTF-8".to_string())?;
    let (new, n) = replace_in_text(matcher, &text, replacement, expand)?;
    if n > 0 && new != text {
        crate::util::write_atomic(path, new.as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use std::collections::BTreeMap;
    use std::fs;

    fn run(root: &Path, q: SearchQuery) -> (BTreeMap<String, Vec<LineMatch>>, SearchEvent) {
        let mut h = Search::start(root.to_path_buf(), q, noop_waker());
        let mut files = BTreeMap::new();
        let mut done = None;
        assert!(wait_until(10, || {
            for e in h.poll() {
                match e {
                    SearchEvent::Files(fs) => {
                        for f in fs {
                            // `/`-separated on every platform, so expectations read the same.
                            let rel = f.path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                            files.insert(rel, f.matches);
                        }
                    }
                    d => done = Some(d),
                }
            }
            done.is_some()
        }));
        (files, done.unwrap())
    }

    fn q(p: &str) -> SearchQuery {
        SearchQuery { pattern: p.into(), ..Default::default() }
    }

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        fs::write(r.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(r.join("a.rs"), "fn main() {}\nlet Foo = 1;\nfoo foobar\n").unwrap();
        fs::write(r.join("b.txt"), "nothing\nfoo\n").unwrap();
        fs::write(r.join("ignored.txt"), "foo\n").unwrap();
        fs::write(r.join("bin.dat"), b"foo\0\x01\x02 foo").unwrap();
        fs::create_dir(r.join("sub")).unwrap();
        fs::write(r.join("sub/c.rs"), "// foo in sub\n").unwrap();
        fs::create_dir(r.join(".git")).unwrap();
        fs::write(r.join(".git/x"), "foo\n").unwrap();
        (d, r)
    }

    #[test]
    fn literal_case_and_word() {
        let (_d, r) = setup();
        let (f, done) = run(&r, q("foo"));
        assert_eq!(f.keys().cloned().collect::<Vec<_>>(), ["a.rs", "b.txt", "sub/c.rs"]);
        assert_eq!(f["a.rs"].len(), 2);
        assert_eq!(f["a.rs"][1].line_number, 3);
        assert_eq!(f["a.rs"][1].ranges, vec![0..3, 4..7]);
        assert!(matches!(done, SearchEvent::Done { total_matches: 4, truncated: false, .. }));

        let (f, _) = run(&r, SearchQuery { case_sensitive: true, ..q("foo") });
        assert_eq!(f["a.rs"].len(), 1);
        let (f, _) = run(&r, SearchQuery { whole_word: true, ..q("foo") });
        assert_eq!(f["a.rs"][0].ranges, vec![4..7]);
        assert_eq!(f["a.rs"][1].ranges, vec![0..3]);
        // Literal mode escapes regex metacharacters.
        let (f, _) = run(&r, q("main()"));
        assert_eq!(f.len(), 1);
    }

    #[test]
    fn regex_and_globs() {
        let (_d, r) = setup();
        let (f, _) = run(&r, SearchQuery { regex: true, ..q(r"fo+\w*") });
        assert!(f.contains_key("a.rs"));
        assert_eq!(f["a.rs"][1].ranges, vec![0..3, 4..10]);
        let (f, _) = run(&r, SearchQuery { include_globs: vec!["*.rs".into()], ..q("foo") });
        assert_eq!(f.keys().cloned().collect::<Vec<_>>(), ["a.rs", "sub/c.rs"]);
        let (f, _) = run(&r, SearchQuery { exclude_globs: vec!["sub/**".into(), "*.txt".into()], ..q("foo") });
        assert_eq!(f.keys().cloned().collect::<Vec<_>>(), ["a.rs"]);
        let (_, done) = run(&r, SearchQuery { regex: true, ..q("(unclosed") });
        assert!(matches!(done, SearchEvent::Error(_)));
    }

    #[test]
    fn cap_truncation_and_cancel() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        fs::write(r.join("many.txt"), "hit\n".repeat(500)).unwrap();
        let (f, done) = run(&r, SearchQuery { max_results: 10, ..q("hit") });
        assert_eq!(f["many.txt"].len(), 10);
        assert!(matches!(done, SearchEvent::Done { truncated: true, .. }));

        let long = format!("{}needle{}", "x".repeat(1000), "y".repeat(1000));
        fs::write(r.join("long.txt"), &long).unwrap();
        let (f, _) = run(&r, q("needle"));
        let m = &f["long.txt"][0];
        assert!(m.line_text.len() <= MAX_LINE_BYTES);
        assert_eq!(&m.line_text[m.ranges[0].clone()], "needle");

        // Cancel promptly on a big tree.
        for i in 0..300 {
            fs::write(r.join(format!("f{i}.txt")), "hit\n".repeat(50)).unwrap();
        }
        let mut h = Search::start(r.clone(), q("hit"), noop_waker());
        h.cancel();
        let mut end = None;
        assert!(wait_until(10, || {
            for e in h.poll() {
                if let SearchEvent::Done { cancelled, .. } = e {
                    end = Some(cancelled);
                }
            }
            end.is_some()
        }));
        assert_eq!(end, Some(true));
        drop(Search::start(r, q("hit"), noop_waker())); // drop cancels; must not hang or panic
    }

    #[test]
    fn replace() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let a = r.join("a.txt");
        let b = r.join("b.txt");
        let bad = r.join("bad.bin");
        fs::write(&a, "foo=1\nbar=2\r\nfoo=3\n").unwrap();
        fs::write(&b, "nothing\n").unwrap();
        fs::write(&bad, [0xffu8, 0xfe, b'f', b'o', b'o']).unwrap();
        let qq = SearchQuery { regex: true, case_sensitive: true, ..q(r"(\w+)=(\d)") };
        let out = replace_in_files(&qq, "$2:$1", &[a.clone(), b.clone(), bad.clone(), r.join("missing")]);
        assert_eq!(*out[0].result.as_ref().unwrap(), 3);
        assert_eq!(*out[1].result.as_ref().unwrap(), 0);
        assert!(out[2].result.is_err() && out[3].result.is_err());
        assert_eq!(fs::read_to_string(&a).unwrap(), "1:foo\n2:bar\r\n3:foo\n");
        // Literal mode does not expand `$`.
        let out = replace_in_files(&q("1:foo"), "$1", std::slice::from_ref(&a));
        assert_eq!(*out[0].result.as_ref().unwrap(), 1);
        assert_eq!(fs::read_to_string(&a).unwrap(), "$1\n2:bar\r\n3:foo\n");
    }

    #[test]
    fn invalid_utf8_ranges_are_char_boundaries() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        fs::write(root.join("latin1.txt"), b"caf\xe9 foo \xe9\xe9foo\xff\n").unwrap();
        let (f, _) = run(&root, q("foo"));
        let m = &f["latin1.txt"][0];
        assert_eq!(m.ranges.len(), 2);
        for r in &m.ranges {
            assert!(m.line_text.is_char_boundary(r.start) && m.line_text.is_char_boundary(r.end));
            assert_eq!(&m.line_text[r.clone()], "foo");
        }
        assert_eq!(m.line_text, "caf\u{fffd} foo \u{fffd}\u{fffd}foo\u{fffd}");
    }

    #[test]
    fn invalid_utf8_ranges_after_truncation() {
        let mut line = Vec::new();
        for _ in 0..200 {
            line.extend_from_slice(b"\xe9\xe9 ");
        }
        line.extend_from_slice(b"needle ");
        line.extend_from_slice("tail\u{e9}".repeat(100).as_bytes());
        let start = line.windows(6).position(|w| w == b"needle").unwrap();
        let (text, ranges, offset) = truncate_line(&line, std::slice::from_ref(&(start..start + 6)));
        assert!(text.len() <= MAX_LINE_BYTES);
        assert!(offset > 0, "a truncated long line reports where its text starts");
        assert_eq!(ranges.len(), 1);
        assert_eq!(&text[ranges[0].clone()], "needle");
        // Range edges inside an invalid run snap outwards to whole replacement chars.
        let (t, r, _) = truncate_line(b"a\xe9\xe9b", std::slice::from_ref(&(2..3)));
        assert_eq!(&t[r[0].clone()], "\u{fffd}");
    }

    #[cfg(unix)]
    #[test]
    fn replace_keeps_mode_and_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("real.sh");
        fs::write(&real, "foo\n").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o750)).unwrap();
        let link = d.path().join("link.sh");
        symlink(&real, &link).unwrap();
        let out = replace_in_files(&q("foo"), "bar", std::slice::from_ref(&link));
        assert_eq!(out[0].result, Ok(1));
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "link survives");
        assert_eq!(fs::read_to_string(&real).unwrap(), "bar\n");
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o750);
    }

    #[test]
    fn replace_respects_whole_word() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.txt");
        fs::write(&p, "foo foobar (foo) foo\n").unwrap();
        let qq = SearchQuery { whole_word: true, case_sensitive: true, ..q("foo") };
        let out = replace_in_files(&qq, "X", std::slice::from_ref(&p));
        assert_eq!(*out[0].result.as_ref().unwrap(), 3);
        assert_eq!(fs::read_to_string(&p).unwrap(), "X foobar (X) X\n");
    }

    fn git(dir: &Path, args: &[&str]) {

        // Windows: Git for Windows usually has core.autocrlf=true globally; test repos use LF.

        if cfg!(windows) && args.first() == Some(&"init") && !args.contains(&"--bare") {

            let _ = std::process::Command::new("git").arg("-C").arg(dir).args(args).output();

            let _ = std::process::Command::new("git").arg("-C").arg(dir).args(["config", "core.autocrlf", "false"]).output();

        }
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "init.defaultBranch=main", "-c", "protocol.file.allow=always"])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// When `.git` is a FILE (a linked worktree, a submodule
    /// checkout) `.git/info/exclude` is ENOTDIR — that is "absent", not hostile, so
    /// `.gitignore` handling stays on and ignored files are not searched.
    #[test]
    fn gitignore_applies_in_a_real_worktree_and_submodule() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let main = r.join("main");
        fs::create_dir(&main).unwrap();
        git(&main, &["init", "-q"]);
        fs::write(main.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(main.join("kept.txt"), "needle\n").unwrap();
        git(&main, &["add", "."]);
        git(&main, &["commit", "-qm", "init"]);
        git(&main, &["worktree", "add", "-q", "../wt"]);
        let wt = r.join("wt");
        assert!(wt.join(".git").is_file(), "a linked worktree has a .git file");
        fs::write(wt.join("ignored.txt"), "needle\n").unwrap();
        assert!(crate::safe_read::ignore_files_ok(&wt));
        let (f, _) = run(&wt, q("needle"));
        assert_eq!(f.keys().cloned().collect::<Vec<_>>(), ["kept.txt"], "worktree");
        // A submodule checkout inside a superproject.
        let sup = r.join("super");
        fs::create_dir(&sup).unwrap();
        git(&sup, &["init", "-q"]);
        git(&sup, &["submodule", "add", "-q", main.to_str().unwrap(), "sub"]);
        let sub = sup.join("sub");
        assert!(sub.join(".git").is_file(), "a submodule has a .git file");
        fs::write(sub.join("ignored.txt"), "needle\n").unwrap();
        let (f, _) = run(&sub, q("needle"));
        assert_eq!(f.keys().cloned().collect::<Vec<_>>(), ["kept.txt"], "submodule root");
        let (f, _) = run(&sup, q("needle"));
        assert_eq!(f.keys().cloned().collect::<Vec<_>>(), ["sub/kept.txt"], "superproject walk into the submodule");
    }
}

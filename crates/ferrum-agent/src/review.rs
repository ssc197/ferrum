//! Review-layer data, deterministic part
//! "Agent-change review layer"): from a finished turn, using only editor-side facts,
//! compute per-file change groups with exact hunks, PROVABLE classifications, risk facts,
//! a risk ordering with its reasons, content-keyed reviewed / unread state, and whether
//! the turn can be reverted alone. Plain data + pure functions; no model calls.
//!
//! Classification is conservative: a hunk is "formatting-only", "rename-only" or "moved
//! code" only when the editor can PROVE it (token streams compared with tree-sitter,
//! exact text equality for moves); anything else is `Unclassified`, never guessed.
//! Syntactic risk scans (new process / network / file-delete call sites) are reported as
//! "detected" or "none detected": evidence, not proof.

use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;

use regex::Regex;

use crate::activity::{ActivityLog, EntryId, Kind, Status, TurnId};
use crate::audit::{AuditFlag, Flag};
use crate::diff::line_hunks;
use crate::util::fnv64;

/// One file's change in a turn.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileChange {
    pub path: PathBuf,
    /// Relative to its workspace root, `/`-separated (for globs and test detection).
    pub rel: String,
    /// `None`: the file did not exist before.
    pub before: Option<String>,
    /// `None`: the file was deleted.
    pub after: Option<String>,
    /// Other authors (the user, tools) edited the file during the turn.
    pub others_edited: bool,
    pub binary: bool,
    pub outside_workspace: bool,
}

impl FileChange {
    /// Build from a document: `before` = the text at the turn's first-edit frontier
    /// (`None` when evicted: the change is then "unavailable", see `before_unavailable`).
    pub fn from_buffer(path: PathBuf, rel: String, buf: &ferrum_text::Buffer, tf: &crate::runtime::TurnFile, group: ferrum_text::oplog::GroupId) -> Option<FileChange> {
        let before = if tf.created && tf.frontier_before.is_empty() { None } else { Some(buf.version_at(&tf.frontier_before).ok()?.to_string()) };
        let ops = buf.ops().ok()?;
        let first = ops.iter().position(|o| o.group == group);
        let others_edited = first.is_some_and(|i| ops[i..].iter().any(|o| o.group != group && o.origin == ferrum_text::oplog::OpOrigin::Edit));
        Some(FileChange { path, rel, before, after: Some(buf.text()), others_edited, binary: false, outside_workspace: false })
    }
}

/// Inputs beyond the file changes.
#[derive(Clone, Debug, Default)]
pub struct ReviewInput {
    pub files: Vec<FileChange>,
    /// User-marked sensitive globs (user settings).
    pub sensitive: Vec<String>,
    /// Context-audit flags of the turn.
    pub audit: Vec<AuditFlag>,
    /// Side effects that a revert does not undo (commands run, files deleted by the
    /// agent's own tools, network fetches), already described.
    pub side_effects: Vec<String>,
}

/// Content key of a hunk: a later edit that changes the hunk makes it unread again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HunkKey(pub u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Class {
    /// Same tokens, only whitespace between them changed (proof: tree-sitter token
    /// streams equal, string / comment text exact, line breaks between tokens kept where
    /// they were: automatic-semicolon languages cannot change meaning).
    FormattingOnly,
    /// Same token stream except a consistent, one-to-one renaming of identifiers within
    /// this file (cross-file correctness is NOT proven).
    RenameOnly { renames: Vec<(String, String)> },
    /// Lines removed here appear byte-for-byte (up to a uniform indentation shift) as an
    /// insertion elsewhere in the same turn: (file index, hunk index) of the other side.
    MovedCode { counterpart: (usize, usize), indent_shift: i32 },
    Unclassified,
}

impl Class {
    pub fn collapsible(&self) -> bool {
        !matches!(self, Class::Unclassified)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub key: HunkKey,
    /// 0-based, half-open line ranges.
    pub old_lines: Range<usize>,
    pub new_lines: Range<usize>,
    pub old_text: String,
    pub new_text: String,
    pub class: Class,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CallKind {
    Process,
    Network,
    FileDelete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Risk {
    OutsideWorkspace,
    SensitivePath { pattern: String },
    NewDependency { manifest: String, name: String },
    LockfileChanged,
    /// A new call site detected by a syntactic scan of added lines (heuristic).
    CallSite { kind: CallKind, line: usize, text: String },
    /// The scan ran and found nothing (evidence, not proof).
    NoneDetected { kind: CallKind },
    PublicApiChanged { removed: Vec<String>, added: Vec<String> },
    TestFileDeleted,
    TestsRemoved { before: usize, after: usize },
    AssertionsRemoved { before: usize, after: usize },
    TestsSkipped { line: usize, text: String },
    TestsChanged,
    FileDeleted,
    Binary,
    Large { lines: usize, bytes: usize },
    UserEditedDuringTurn,
    Audit(Flag),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RiskFact {
    pub risk: Risk,
    pub weight: u32,
    /// What the UI shows ("New dependency `reqwest` in Cargo.toml").
    pub reason: String,
    /// The hunk it was found in, if any.
    pub hunk: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileReview {
    pub path: PathBuf,
    pub rel: String,
    pub hunks: Vec<Hunk>,
    pub facts: Vec<RiskFact>,
    /// The whole file's change is provably formatting / rename only.
    pub file_class: Class,
    pub score: u32,
    pub is_test: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnReview {
    pub files: Vec<FileReview>,
    /// File indices, riskiest first (score, then path), with the reasons in each file's
    /// `facts` (sorted by weight).
    pub order: Vec<usize>,
    pub not_reversed: Vec<String>,
}

// ---------------------------------------------------------------- tests / manifests

/// Is this a test file (by path convention)?
pub fn is_test_path(rel: &str) -> bool {
    let l = rel.to_ascii_lowercase();
    let name = l.rsplit('/').next().unwrap_or(&l);
    l.split('/').any(|s| matches!(s, "tests" | "test" | "__tests__" | "spec" | "testdata"))
        || name.starts_with("test_")
        || name.ends_with("_test.go")
        || name.ends_with("_test.py")
        || name.ends_with("_tests.rs")
        || [".test.", ".spec."].iter().any(|m| name.contains(m))
}

fn count(re: &Regex, text: &str) -> usize {
    re.find_iter(text).count()
}

struct Patterns {
    tests: Regex,
    asserts: Regex,
    skips: Regex,
    api: Vec<(&'static str, Regex)>,
    calls: Vec<(CallKind, Regex)>,
}

fn patterns() -> &'static Patterns {
    static P: std::sync::OnceLock<Patterns> = std::sync::OnceLock::new();
    P.get_or_init(|| {
        let r = |s: &str| Regex::new(s).expect("static regex");
        Patterns {
            tests: r(r"(?m)^\s*#\[(tokio::)?test\]|^\s*def test_\w+|^\s*(it|test)\s*\(|^\s*func Test\w+\(|@Test\b|^\s*TEST(_F)?\s*\("),
            asserts: r(r"\bassert\w*!?\s*\(|\bassert\s|\bexpect\s*\(|\.should\b|\bt\.(Error|Fatal|Fail)\w*\(|\bEXPECT_\w+\(|\bASSERT_\w+\("),
            skips: r(r"#\[ignore\]|@pytest\.mark\.skip|@unittest\.skip|\b(it|describe|test)\.skip\s*\(|\bxit\s*\(|\bxdescribe\s*\(|\bt\.Skip\w*\(|@Disabled\b|GTEST_SKIP"),
            api: vec![
                ("rust", r(r"(?m)^\s*pub\s+(async\s+)?(unsafe\s+)?(fn|struct|enum|trait|type|const|static|mod|union)\s+\w+[^{;]*")),
                ("js", r(r"(?m)^\s*export\s+(default\s+)?(async\s+)?(function|class|const|let|var|interface|type|enum)\s*\*?\s*\w+[^{=]*")),
                ("py", r(r"(?m)^(async\s+)?def\s+[A-Za-z]\w*\s*\([^)]*\)|^class\s+[A-Za-z]\w*")),
                ("go", r(r"(?m)^func\s+(\([^)]*\)\s*)?[A-Z]\w*\s*\([^)]*\)|^type\s+[A-Z]\w*")),
            ],
            calls: vec![
                (CallKind::Process, r(r"\bCommand::new\b|\bstd::process\b|\bsubprocess\.|\bos\.system\s*\(|\bos\.popen\s*\(|\bchild_process\b|\bexecSync\s*\(|\bspawnSync?\s*\(|\bexec\.Command\s*\(|\bsyscall\.Exec\b|\bpopen\s*\(|\bsystem\s*\(|\bexecv[pe]?\s*\(|\bRuntime\.getRuntime\(\)\.exec\b|\bProcessBuilder\b")),
                (CallKind::Network, r(r"\bTcpStream\b|\bUdpSocket\b|\breqwest\b|\bureq\b|\bhyper::|\brequests\.(get|post|put|delete|request|Session)\b|\burllib\b|\bhttpx\b|\bsocket\.socket\b|\bfetch\s*\(|\baxios\b|\bhttps?\.request\s*\(|\bnet\.(connect|createConnection|Dial)\b|\bhttp\.(Get|Post|NewRequest)\b|\bnew\s+WebSocket\b|\bXMLHttpRequest\b|\bcurl\s|\bwget\s|\bsocket\s*\(\s*AF_")),
                (CallKind::FileDelete, r(r"\bremove_file\b|\bremove_dir(_all)?\b|\bos\.(remove|unlink|rmdir|removedirs)\s*\(|\bshutil\.rmtree\b|\.unlink\s*\(|\bfs\.(rm|rmSync|unlink|unlinkSync|rmdir|rmdirSync)\b|\brimraf\b|\bos\.Remove(All)?\s*\(|\bunlink\s*\(|\bremove\s*\(\s*\w|\brm\s+-[a-zA-Z]*[rf]")),
            ],
        }
    })
}

fn api_lang(rel: &str) -> Option<&'static str> {
    let ext = rel.rsplit('.').next().unwrap_or("");
    Some(match ext {
        "rs" => "rust",
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts" => "js",
        "py" => "py",
        "go" => "go",
        _ => return None,
    })
}

fn api_items(lang: &str, text: &str) -> HashSet<String> {
    let p = patterns();
    let re = &p.api.iter().find(|(l, _)| *l == lang).expect("lang").1;
    re.find_iter(text).map(|m| m.as_str().split_whitespace().collect::<Vec<_>>().join(" ")).collect()
}

/// Dependency names declared in a manifest (by file name). `None`: not a manifest.
pub fn dependencies(rel: &str, text: &str) -> Option<HashSet<String>> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let mut out = HashSet::new();
    match name {
        "Cargo.toml" | "pyproject.toml" => {
            let mut in_deps = false;
            let mut in_array = false;
            for line in text.lines() {
                let t = line.trim();
                if t.starts_with('[') {
                    let sec = t.trim_matches(|c| c == '[' || c == ']');
                    in_deps = sec.ends_with("dependencies") || sec.contains("dependencies.") || sec == "project.optional-dependencies";
                    in_array = false;
                    if let Some(d) = sec.split("dependencies.").nth(1) {
                        out.insert(d.trim_matches('"').to_string());
                    }
                    continue;
                }
                if name == "pyproject.toml" && (t.starts_with("dependencies") && t.contains('[')) {
                    in_array = true;
                }
                if in_array {
                    for part in t.split(',') {
                        let s = part.trim().trim_start_matches("dependencies").trim_start_matches(['=', ' ', '[']).trim();
                        let s = s.trim_matches(|c| c == '"' || c == '\'' || c == ']');
                        let n: String = s.chars().take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_' || *c == '.').collect();
                        if !n.is_empty() {
                            out.insert(n);
                        }
                    }
                    if t.contains(']') {
                        in_array = false;
                    }
                    continue;
                }
                if in_deps && let Some((k, _)) = t.split_once('=') {
                    let k = k.trim().trim_matches('"');
                    if !k.is_empty() && !k.starts_with('#') {
                        out.insert(k.to_string());
                    }
                }
            }
        }
        "package.json" => {
            let v: serde_json::Value = serde_json::from_str(text).ok()?;
            for sec in ["dependencies", "devDependencies", "peerDependencies", "optionalDependencies"] {
                if let Some(o) = v.get(sec).and_then(|x| x.as_object()) {
                    out.extend(o.keys().cloned());
                }
            }
        }
        n if n.starts_with("requirements") && n.ends_with(".txt") => {
            for line in text.lines() {
                let t = line.trim();
                if t.is_empty() || t.starts_with('#') || t.starts_with('-') {
                    continue;
                }
                let n: String = t.chars().take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_' || *c == '.').collect();
                if !n.is_empty() {
                    out.insert(n.to_lowercase());
                }
            }
        }
        "go.mod" => {
            let mut block = false;
            for line in text.lines() {
                let t = line.trim();
                if t.starts_with("require (") {
                    block = true;
                    continue;
                }
                if block && t == ")" {
                    block = false;
                    continue;
                }
                let dep = if block { Some(t) } else { t.strip_prefix("require ") };
                if let Some(d) = dep.and_then(|d| d.split_whitespace().next()).filter(|d| !d.is_empty() && !d.starts_with("//")) {
                    out.insert(d.to_string());
                }
            }
        }
        "Gemfile" => {
            let re = Regex::new(r#"(?m)^\s*gem\s+['"]([^'"]+)['"]"#).ok()?;
            out.extend(re.captures_iter(text).map(|c| c[1].to_string()));
        }
        _ => return None,
    }
    Some(out)
}

fn is_lockfile(rel: &str) -> bool {
    let n = rel.rsplit('/').next().unwrap_or(rel);
    matches!(n, "Cargo.lock" | "package-lock.json" | "yarn.lock" | "pnpm-lock.yaml" | "poetry.lock" | "go.sum" | "Gemfile.lock" | "uv.lock" | "bun.lockb" | "composer.lock")
}

fn is_comment_line(t: &str) -> bool {
    let t = t.trim_start();
    t.starts_with("//") || t.starts_with('#') || t.starts_with("/*") || t.starts_with('*') || t.starts_with("--")
}

// ---------------------------------------------------------------- the review

/// Compute the review of one turn.
pub fn review(input: &ReviewInput) -> TurnReview {
    let mut files: Vec<FileReview> = Vec::new();
    for fc in &input.files {
        files.push(review_file(fc, input));
    }
    detect_moves(&mut files, input);
    // audit flags per file
    for f in &input.audit {
        let path = match &f.flag {
            Flag::EditedWithoutRead { path }
            | Flag::EditOutsideReadRanges { path, .. }
            | Flag::StaleRead { path, .. }
            | Flag::PartialReadThenEditBelow { path, .. }
            | Flag::UserEditedSameLines { path, .. }
            | Flag::ClaimedReadNotObserved { path, .. } => Some(path),
            _ => None,
        };
        let (w, why) = audit_weight(&f.flag);
        let target = path.and_then(|p| files.iter_mut().find(|x| &x.path == p));
        match target {
            Some(fr) => fr.facts.push(RiskFact { risk: Risk::Audit(f.flag.clone()), weight: w, reason: why, hunk: None }),
            None => {
                // turn-wide flags (no verification, commands) go on every changed file
                if path.is_none() {
                    for fr in files.iter_mut() {
                        fr.facts.push(RiskFact { risk: Risk::Audit(f.flag.clone()), weight: w / 2, reason: why.clone(), hunk: None });
                    }
                }
            }
        }
    }
    // tests changed in the same run as code
    let code_changed = files.iter().any(|f| !f.is_test && !f.hunks.is_empty());
    for f in files.iter_mut() {
        if f.is_test && code_changed && !f.hunks.is_empty() && !f.facts.iter().any(|x| matches!(x.risk, Risk::TestsChanged)) {
            f.facts.push(RiskFact { risk: Risk::TestsChanged, weight: 20, reason: "Tests were changed in the same run as the code they test".into(), hunk: None });
        }
    }
    for f in files.iter_mut() {
        f.facts.sort_by_key(|x| std::cmp::Reverse(x.weight));
        let unclassified = f.hunks.iter().filter(|h| h.class == Class::Unclassified).count() as u32;
        // the strongest fact dominates; the others add up at half weight
        let max = f.facts.iter().map(|x| x.weight).max().unwrap_or(0);
        let sum: u32 = f.facts.iter().map(|x| x.weight).sum();
        f.score = max * 4 + sum / 2 + (unclassified * 5).min(25);
    }
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by(|&a, &b| files[b].score.cmp(&files[a].score).then_with(|| files[a].rel.cmp(&files[b].rel)));
    TurnReview { files, order, not_reversed: input.side_effects.clone() }
}

fn audit_weight(f: &Flag) -> (u32, String) {
    match f {
        Flag::StaleRead { path, refused, .. } => (
            60,
            if *refused {
                format!("The agent tried to overwrite {} based on an outdated read", path.display())
            } else {
                format!("{} changed between the agent's read and its edit", path.display())
            },
        ),
        Flag::UserEditedSameLines { path, .. } => (55, format!("You edited the same lines of {} during the run", path.display())),
        Flag::EditedWithoutRead { path } => (45, format!("The agent edited {} without reading it", path.display())),
        Flag::PartialReadThenEditBelow { path, read_up_to, edit_line, .. } => {
            (40, format!("The agent read only lines 1-{read_up_to} of {} and edited line {}", path.display(), edit_line + 1))
        }
        Flag::EditOutsideReadRanges { path, .. } => (35, format!("The agent edited parts of {} it did not read", path.display())),
        Flag::ClaimedReadNotObserved { path, .. } => (30, format!("The agent said it read {} but the editor saw no read", path.display())),
        Flag::NoVerification { files } => (30, format!("{files} file(s) changed and no test, build or type check ran afterwards")),
        Flag::CommandOutputTruncated { argv } => (15, format!("Output of `{}` was truncated", argv.join(" "))),
        Flag::CommandOutputIgnored { argv } => (15, format!("The agent did not look at the result of `{}`", argv.join(" "))),
    }
}

fn review_file(fc: &FileChange, input: &ReviewInput) -> FileReview {
    let before = fc.before.as_deref().unwrap_or("");
    let after = fc.after.as_deref().unwrap_or("");
    let mut facts = Vec::new();
    let is_test = is_test_path(&fc.rel);
    let push = |facts: &mut Vec<RiskFact>, risk: Risk, weight: u32, reason: String, hunk: Option<usize>| facts.push(RiskFact { risk, weight, reason, hunk });
    if fc.outside_workspace {
        push(&mut facts, Risk::OutsideWorkspace, 100, format!("{} is outside the workspace", fc.path.display()), None);
    }
    if let Some(g) = input.sensitive.iter().find(|g| crate::glob::matches(g, &fc.rel, true)) {
        push(&mut facts, Risk::SensitivePath { pattern: g.clone() }, 90, format!("{} is under a path you marked sensitive (`{g}`)", fc.rel), None);
    }
    if fc.binary || before.contains('\0') || after.contains('\0') {
        push(&mut facts, Risk::Binary, 40, format!("{} is a binary file: not reviewable as text", fc.rel), None);
        return FileReview { path: fc.path.clone(), rel: fc.rel.clone(), hunks: vec![], facts, file_class: Class::Unclassified, score: 0, is_test };
    }
    if fc.after.is_none() {
        push(&mut facts, Risk::FileDeleted, 50, format!("{} was deleted", fc.rel), None);
        if is_test {
            push(&mut facts, Risk::TestFileDeleted, 70, format!("Test file {} was deleted", fc.rel), None);
        }
    }
    if fc.others_edited {
        push(&mut facts, Risk::UserEditedDuringTurn, 25, format!("Someone else also edited {} during the run", fc.rel), None);
    }
    // hunks
    let bl: Vec<&str> = before.split_inclusive('\n').collect();
    let al: Vec<&str> = after.split_inclusive('\n').collect();
    let mut hunks: Vec<Hunk> = line_hunks(before, after)
        .into_iter()
        .map(|h| {
            let old_text: String = bl[h.old.clone()].concat();
            let new_text: String = al[h.new.clone()].concat();
            let key = HunkKey(fnv64(&[fc.rel.as_bytes(), old_text.as_bytes(), new_text.as_bytes()]));
            Hunk { key, old_lines: h.old, new_lines: h.new, old_text, new_text, class: Class::Unclassified }
        })
        .collect();
    let added: usize = hunks.iter().map(|h| h.new_lines.len()).sum();
    let removed: usize = hunks.iter().map(|h| h.old_lines.len()).sum();
    if added + removed > 500 || after.len().abs_diff(before.len()) > 256 * 1024 {
        push(&mut facts, Risk::Large { lines: added + removed, bytes: after.len() }, 30, format!("Large change: {} lines", added + removed), None);
    }
    // provable classification of the whole file
    let file_class = if fc.before.is_some() && fc.after.is_some() { classify_file(&fc.rel, before, after) } else { Class::Unclassified };
    if file_class.collapsible() {
        for h in hunks.iter_mut() {
            h.class = file_class.clone();
        }
    }
    // dependencies
    if let Some(after_deps) = fc.after.as_deref().and_then(|a| dependencies(&fc.rel, a)) {
        let before_deps = dependencies(&fc.rel, before).unwrap_or_default();
        let mut new: Vec<&String> = after_deps.difference(&before_deps).collect();
        new.sort();
        for d in new {
            push(&mut facts, Risk::NewDependency { manifest: fc.rel.clone(), name: d.clone() }, 80, format!("New dependency `{d}` in {}", fc.rel), None);
        }
    }
    if is_lockfile(&fc.rel) && !hunks.is_empty() {
        push(&mut facts, Risk::LockfileChanged, 25, format!("Lock file {} changed", fc.rel), None);
    }
    // call sites in added lines (not for provably formatting / rename-only changes)
    if !file_class.collapsible() {
        let p = patterns();
        for (kind, re) in &p.calls {
            let mut found = false;
            for (hi, h) in hunks.iter().enumerate() {
                let removed_lines: HashSet<&str> = h.old_text.lines().map(str::trim).collect();
                for (k, line) in h.new_text.lines().enumerate() {
                    let t = line.trim();
                    if t.is_empty() || is_comment_line(t) || removed_lines.contains(t) || !re.is_match(t) {
                        continue;
                    }
                    found = true;
                    let what = match kind {
                        CallKind::Process => "process start",
                        CallKind::Network => "network call",
                        CallKind::FileDelete => "file deletion",
                    };
                    let w = match kind {
                        CallKind::Process => 70,
                        _ => 60,
                    };
                    let line_no = h.new_lines.start + k;
                    push(&mut facts, Risk::CallSite { kind: *kind, line: line_no, text: t.chars().take(160).collect() }, w, format!("New {what} detected in {} line {}", fc.rel, line_no + 1), Some(hi));
                }
            }
            if !found && !hunks.is_empty() {
                facts.push(RiskFact { risk: Risk::NoneDetected { kind: *kind }, weight: 0, reason: format!("No new {} detected (syntactic scan)", match kind { CallKind::Process => "process starts", CallKind::Network => "network calls", CallKind::FileDelete => "file deletions" }), hunk: None });
            }
        }
    }
    // public API
    if let Some(lang) = api_lang(&fc.rel)
        && !file_class.collapsible()
        && !is_test
    {
        let b = api_items(lang, before);
        let a = api_items(lang, after);
        let mut removed: Vec<String> = b.difference(&a).cloned().collect();
        let mut added: Vec<String> = a.difference(&b).cloned().collect();
        removed.sort();
        added.sort();
        if !removed.is_empty() {
            let w = 50;
            push(&mut facts, Risk::PublicApiChanged { removed: removed.clone(), added: added.clone() }, w, format!("Public API changed in {}: {} item(s) removed or changed", fc.rel, removed.len()), None);
        } else if !added.is_empty() {
            push(&mut facts, Risk::PublicApiChanged { removed: vec![], added: added.clone() }, 15, format!("Public API added in {}: {}", fc.rel, added.len()), None);
        }
    }
    // tests deleted / weakened
    let p = patterns();
    let tb = count(&p.tests, before);
    let ta = count(&p.tests, after);
    if ta < tb {
        push(&mut facts, Risk::TestsRemoved { before: tb, after: ta }, 70, format!("{} test(s) removed from {}", tb - ta, fc.rel), None);
    }
    if is_test || tb > 0 {
        let ab = count(&p.asserts, before);
        let aa = count(&p.asserts, after);
        if aa < ab {
            push(&mut facts, Risk::AssertionsRemoved { before: ab, after: aa }, 65, format!("{} assertion(s) removed from {}", ab - aa, fc.rel), None);
        }
        for (hi, h) in hunks.iter().enumerate() {
            for (k, line) in h.new_text.lines().enumerate() {
                if p.skips.is_match(line) && !h.old_text.contains(line.trim()) {
                    push(&mut facts, Risk::TestsSkipped { line: h.new_lines.start + k, text: line.trim().into() }, 65, format!("A test was disabled in {} line {}", fc.rel, h.new_lines.start + k + 1), Some(hi));
                }
            }
        }
    }
    FileReview { path: fc.path.clone(), rel: fc.rel.clone(), hunks, facts, file_class, score: 0, is_test }
}

fn indent_of(l: &str) -> usize {
    l.len() - l.trim_start_matches([' ', '\t']).len()
}

fn whitespace_sensitive(rel: &str) -> bool {
    let n = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
    let ext = n.rsplit('.').next().unwrap_or("");
    matches!(ext, "py" | "pyi" | "yaml" | "yml" | "md" | "markdown" | "mk" | "haml" | "pug" | "sass" | "nim" | "fs" | "coffee") || n == "makefile"
}

/// Does `ins` equal `del` up to one uniform indentation shift? Returns the shift.
fn same_up_to_indent(del: &str, ins: &str, allow_shift: bool) -> Option<i32> {
    let d: Vec<&str> = del.lines().collect();
    let i: Vec<&str> = ins.lines().collect();
    if d.len() != i.len() || d.is_empty() {
        return None;
    }
    let mut shift: Option<i32> = None;
    for (a, b) in d.iter().zip(&i) {
        if a.trim().is_empty() && b.trim().is_empty() {
            continue;
        }
        if a.trim_start() != b.trim_start() {
            return None;
        }
        let s = indent_of(b) as i32 - indent_of(a) as i32;
        match shift {
            None => shift = Some(s),
            Some(x) if x != s => return None,
            _ => {}
        }
    }
    let s = shift.unwrap_or(0);
    if s != 0 && !allow_shift {
        return None;
    }
    Some(s)
}

fn substantial(text: &str) -> bool {
    text.lines().filter(|l| !l.trim().is_empty()).count() >= 2 && text.chars().filter(|c| !c.is_whitespace()).count() >= 40
}

fn detect_moves(files: &mut [FileReview], _input: &ReviewInput) {
    let mut dels: Vec<(usize, usize)> = Vec::new();
    let mut inss: Vec<(usize, usize)> = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        for (hi, h) in f.hunks.iter().enumerate() {
            if h.class != Class::Unclassified {
                continue;
            }
            if h.new_text.is_empty() && substantial(&h.old_text) {
                dels.push((fi, hi));
            } else if h.old_text.is_empty() && substantial(&h.new_text) {
                inss.push((fi, hi));
            }
        }
    }
    let mut used: HashSet<(usize, usize)> = HashSet::new();
    for d in dels {
        let del = files[d.0].hunks[d.1].old_text.clone();
        let allow = !whitespace_sensitive(&files[d.0].rel);
        let Some(&ins) = inss.iter().find(|i| !used.contains(i) && same_up_to_indent(&del, &files[i.0].hunks[i.1].new_text, allow && !whitespace_sensitive(&files[i.0].rel)).is_some()) else {
            continue;
        };
        let shift = same_up_to_indent(&del, &files[ins.0].hunks[ins.1].new_text, true).unwrap_or(0);
        used.insert(ins);
        files[d.0].hunks[d.1].class = Class::MovedCode { counterpart: ins, indent_shift: shift };
        files[ins.0].hunks[ins.1].class = Class::MovedCode { counterpart: d, indent_shift: shift };
    }
}

/// Whole-file provable classification (needs the `syntax` feature; otherwise always
/// `Unclassified`).
pub fn classify_file(rel: &str, before: &str, after: &str) -> Class {
    #[cfg(feature = "syntax")]
    {
        if before == after || whitespace_sensitive(rel) {
            return Class::Unclassified;
        }
        syntax::classify(rel, before, after).unwrap_or(Class::Unclassified)
    }
    #[cfg(not(feature = "syntax"))]
    {
        let _ = (rel, before, after);
        Class::Unclassified
    }
}

#[cfg(feature = "syntax")]
mod syntax {
    use super::Class;
    use std::collections::HashMap;

    struct Tok {
        kind: u16,
        start: usize,
        end: usize,
        literal: bool,
        ident: bool,
    }

    fn literalish(kind: &str) -> bool {
        ["string", "comment", "char", "template", "heredoc", "regex", "raw", "doc"].iter().any(|k| kind.contains(k))
    }

    fn tokens(rel: &str, text: &str) -> Option<Vec<Tok>> {
        let reg = ferrum_syntax::LanguageRegistry::builtin();
        let lang = reg.by_path(std::path::Path::new(rel))?;
        if matches!(lang.id, "python" | "yaml" | "markdown" | "markdown_inline" | "plaintext" | "html" | "toml" | "shellscript") {
            return None; // whitespace / newline sensitive, or no reliable tokenization
        }
        let g = lang.grammar()?;
        let mut p = tree_sitter::Parser::new();
        p.set_language(g.ts_language()).ok()?;
        let tree = p.parse(text, None)?;
        let root = tree.root_node();
        if root.has_error() {
            return None;
        }
        let mut out = Vec::new();
        let mut cur = root.walk();
        let mut lit_depth: Vec<bool> = vec![false];
        loop {
            let n = cur.node();
            let lit = *lit_depth.last().unwrap_or(&false) || literalish(n.kind());
            if n.child_count() == 0 {
                if n.is_missing() {
                    return None;
                }
                let r = n.byte_range();
                if r.end > r.start {
                    out.push(Tok { kind: n.kind_id(), start: r.start, end: r.end, literal: lit, ident: n.kind().contains("identifier") });
                }
            }
            if cur.goto_first_child() {
                lit_depth.push(lit);
                continue;
            }
            loop {
                if cur.goto_next_sibling() {
                    break;
                }
                if !cur.goto_parent() {
                    return Some(out);
                }
                lit_depth.pop();
            }
        }
    }

    pub(super) fn classify(rel: &str, before: &str, after: &str) -> Option<Class> {
        let a = tokens(rel, before)?;
        let b = tokens(rel, after)?;
        if a.len() != b.len() || a.is_empty() {
            return None;
        }
        let gap = |text: &str, toks: &[Tok], i: usize| -> String {
            let s = if i == 0 { 0 } else { toks[i - 1].end };
            let e = if i == toks.len() { text.len() } else { toks[i].start };
            text[s.min(e)..e].to_string()
        };
        let mut same_tokens = true;
        let mut renames: HashMap<String, String> = HashMap::new();
        let mut back: HashMap<String, String> = HashMap::new();
        let mut renamed = false;
        for (x, y) in a.iter().zip(&b) {
            if x.kind != y.kind || x.literal != y.literal {
                return None;
            }
            let (tx, ty) = (&before[x.start..x.end], &after[y.start..y.end]);
            if tx != ty {
                same_tokens = false;
                if !(x.ident && y.ident) || x.literal {
                    return None;
                }
            }
            if x.ident {
                // a consistent, one-to-one mapping of every occurrence
                match renames.get(tx) {
                    Some(m) if m != ty => return None,
                    None => {
                        renames.insert(tx.to_string(), ty.to_string());
                    }
                    _ => {}
                }
                match back.get(ty) {
                    Some(m) if m != tx => return None,
                    None => {
                        back.insert(ty.to_string(), tx.to_string());
                    }
                    _ => {}
                }
                renamed |= tx != ty;
            }
        }
        // gaps between tokens
        let mut gaps_equal = true;
        for i in 0..=a.len() {
            let (ga, gb) = (gap(before, &a, i), gap(after, &b, i));
            if ga == gb {
                continue;
            }
            gaps_equal = false;
            if !ga.chars().all(char::is_whitespace) || !gb.chars().all(char::is_whitespace) {
                return None; // something that is not a token and not whitespace changed
            }
            let lit = (i > 0 && a[i - 1].literal && i < a.len() && a[i].literal) || (i > 0 && i < a.len() && (a[i - 1].literal || a[i].literal) && ga.contains('\n') != gb.contains('\n'));
            if lit {
                return None;
            }
            // a line break may not appear or disappear between tokens (ASI, preprocessor)
            if ga.contains('\n') != gb.contains('\n') {
                return None;
            }
        }
        if same_tokens && !gaps_equal {
            return Some(Class::FormattingOnly);
        }
        if renamed && gaps_equal {
            let mut v: Vec<(String, String)> = renames.into_iter().filter(|(a, b)| a != b).collect();
            v.sort();
            return Some(Class::RenameOnly { renames: v });
        }
        None
    }
}

// ---------------------------------------------------------------- reviewed state

/// Which hunks a human marked reviewed (explicit) or saw on screen (passive), keyed by
/// content: when a hunk's text changes its key changes and it is unread again. Ids are
/// stable across runs (FNV of path + texts), so a later persistence can store the keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewState {
    pub reviewed: HashSet<HunkKey>,
    pub seen: HashSet<HunkKey>,
}

impl ReviewState {
    pub fn mark_reviewed(&mut self, k: HunkKey) {
        self.reviewed.insert(k);
    }
    pub fn unmark(&mut self, k: HunkKey) {
        self.reviewed.remove(&k);
    }
    pub fn mark_seen(&mut self, k: HunkKey) {
        self.seen.insert(k);
    }
    pub fn is_reviewed(&self, h: &Hunk) -> bool {
        self.reviewed.contains(&h.key)
    }
    /// Hunks still to read in a review: not marked, not provably collapsible.
    pub fn unread(&self, r: &TurnReview) -> usize {
        r.files.iter().flat_map(|f| &f.hunks).filter(|h| !h.class.collapsible() && !self.reviewed.contains(&h.key)).count()
    }
}

// ---------------------------------------------------------------- revert

/// Can the turn's group be reverted alone in this document?
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Revertable {
    Yes,
    /// Later edits depend on it: the conflicting ranges (current byte ranges) and who
    /// made them.
    Conflicts(Vec<ferrum_text::oplog::RevertConflict>),
    /// Needed history is no longer in memory.
    Evicted,
    /// The group made no change here.
    NotFound,
}

/// Dry-run check (`Buffer::check_revert_group`, changes nothing).
pub fn can_revert(buf: &mut ferrum_text::Buffer, group: ferrum_text::oplog::GroupId) -> Revertable {
    use ferrum_text::oplog::RevertError;
    match buf.check_revert_group(group) {
        Ok(()) => Revertable::Yes,
        Err(RevertError::Conflicts(c)) => Revertable::Conflicts(c),
        Err(RevertError::Evicted) => Revertable::Evicted,
        Err(RevertError::NotFound) => Revertable::NotFound,
    }
}

/// Side effects of a turn that a revert does not undo (commands run, agent-side deletes /
/// moves, network fetches), from the activity log.
pub fn side_effects(log: &ActivityLog, turn: TurnId) -> Vec<String> {
    let mut out = Vec::new();
    for e in log.turn_entries(turn) {
        match &e.kind {
            Kind::Command { argv, exit, .. } if e.status != Status::Denied => {
                out.push(format!("Ran `{}`{}", crate::policy::display_argv(argv), exit.map(|x| format!(" (exit {})", x.code.map_or("?".into(), |c| c.to_string()))).unwrap_or_default()))
            }
            Kind::Tool { tool_kind, title, command, .. } if e.status == Status::Done => match tool_kind {
                crate::protocol::ToolKind::Execute => out.push(format!("The agent ran {}", command.as_deref().map(|c| format!("`{c}`")).unwrap_or_else(|| title.clone()))),
                crate::protocol::ToolKind::Delete => out.push(format!("The agent deleted: {title}")),
                crate::protocol::ToolKind::Move => out.push(format!("The agent moved: {title}")),
                crate::protocol::ToolKind::Fetch => out.push(format!("The agent fetched: {title}")),
                _ => {}
            },
            _ => {}
        }
    }
    out
}

/// Checks that ran in the turn, as evidence ("cargo test: exit 0").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    pub text: String,
    pub passed: Option<bool>,
    pub entry: EntryId,
    pub claimed: bool,
}

pub fn evidence(log: &ActivityLog, turn: TurnId) -> Vec<Evidence> {
    let mut out = Vec::new();
    for e in log.turn_entries(turn) {
        match &e.kind {
            Kind::Command { argv, exit, is_check: true, .. } => out.push(Evidence {
                text: crate::policy::display_argv(argv),
                passed: exit.map(|x| x.code == Some(0)),
                entry: e.id,
                claimed: false,
            }),
            Kind::Tool { tool_kind: crate::protocol::ToolKind::Execute, command: Some(c), .. }
                if crate::runtime::is_check_command(&c.split_whitespace().map(str::to_string).collect::<Vec<_>>()) =>
            {
                out.push(Evidence {
                    text: c.clone(),
                    passed: match e.status {
                        Status::Done => Some(true),
                        Status::Failed => Some(false),
                        _ => None,
                    },
                    entry: e.id,
                    claimed: true,
                })
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(rel: &str, before: &str, after: &str) -> FileChange {
        FileChange { path: PathBuf::from("/w").join(rel), rel: rel.into(), before: Some(before.into()), after: Some(after.into()), ..Default::default() }
    }

    // Parses real code: needs the grammars in the binary.
    #[cfg(all(feature = "syntax", feature = "bundled-grammars"))]
    #[test]
    fn provable_classes() {
        // formatting only
        let c = classify_file("a.rs", "fn main(){let x=1;\n}\n", "fn main() {\n    let x = 1;\n}\n");
        // a newline appeared between `{` and `let`: refused (line breaks must stay)
        assert_eq!(c, Class::Unclassified);
        let c = classify_file("a.rs", "fn main() { let x=1; }\n", "fn main() {   let x = 1;   }\n");
        assert_eq!(c, Class::FormattingOnly);
        // whitespace inside a string is not formatting
        assert_eq!(classify_file("a.rs", "fn f() { let s = \"a b\"; }\n", "fn f() { let s = \"a  b\"; }\n"), Class::Unclassified);
        // comments are compared exactly
        assert_eq!(classify_file("a.rs", "// a b\nfn f() {}\n", "// a  b\nfn f() {}\n"), Class::Unclassified);
        // rename only (consistent, one to one)
        let c = classify_file("a.rs", "fn f(x: i32) -> i32 { x + x }\n", "fn f(y: i32) -> i32 { y + y }\n");
        assert_eq!(c, Class::RenameOnly { renames: vec![("x".into(), "y".into())] });
        // not consistent: only one occurrence renamed
        assert_eq!(classify_file("a.rs", "fn f(x: i32) -> i32 { x + x }\n", "fn f(y: i32) -> i32 { y + x }\n"), Class::Unclassified);
        // not one to one: two names merged into one
        assert_eq!(classify_file("a.rs", "fn f(a: i32, b: i32) {}\n", "fn f(c: i32, c: i32) {}\n"), Class::Unclassified);
        // a real change
        assert_eq!(classify_file("a.rs", "fn f() { 1 }\n", "fn f() { 2 }\n"), Class::Unclassified);
        // Python is whitespace-sensitive: never formatting-only
        assert_eq!(classify_file("a.py", "x = 1\n", "x  =  1\n"), Class::Unclassified);
        // JS: a line break between tokens can change meaning (ASI): refused
        assert_eq!(classify_file("a.js", "return x;\n", "return\nx;\n"), Class::Unclassified);
        assert_eq!(classify_file("a.js", "let a=1;\n", "let a = 1;\n"), Class::FormattingOnly);
        // broken syntax: unclassified
        assert_eq!(classify_file("a.rs", "fn f( {\n", "fn f(  {\n"), Class::Unclassified);
    }

    #[test]
    fn risk_facts_and_order() {
        let block = "    let a = compute_something(1, 2, 3);\n    let b = compute_other(a, 4);\n    println!(\"{a} {b}\");\n";
        let input = ReviewInput {
            files: vec![
                change("Cargo.toml", "[package]\nname = \"x\"\n[dependencies]\nserde = \"1\"\n", "[package]\nname = \"x\"\n[dependencies]\nserde = \"1\"\nreqwest = \"0.12\"\n"),
                change("src/net.rs", "pub fn get() {}\n", "pub fn get() {\n    let s = std::net::TcpStream::connect(\"x:1\");\n    std::process::Command::new(\"sh\");\n}\n"),
                change("src/lib.rs", "pub fn old_api(x: u8) {}\npub fn keep() {}\n", "pub fn keep() {}\n"),
                change("tests/t.rs", "#[test]\nfn a() { assert!(true); }\n#[test]\nfn b() { assert_eq!(1, 1); }\n", "#[test]\nfn a() { assert!(true); }\n#[test]\n#[ignore]\nfn b() {}\n"),
                change("src/a.rs", &format!("fn one() {{\n{block}}}\nfn two() {{\n}}\n"), "fn one() {\n}\nfn two() {\n}\n"),
                change("src/b.rs", "fn three() {\n}\n", &format!("fn three() {{\n{block}}}\n")),
                change("secrets/key.txt", "a\n", "b\n"),
            ],
            sensitive: vec!["secrets/**".into()],
            ..Default::default()
        };
        let r = review(&input);
        let by = |rel: &str| r.files.iter().find(|f| f.rel == rel).unwrap();
        assert!(by("Cargo.toml").facts.iter().any(|f| matches!(&f.risk, Risk::NewDependency { name, .. } if name == "reqwest")));
        let net = by("src/net.rs");
        assert!(net.facts.iter().any(|f| matches!(f.risk, Risk::CallSite { kind: CallKind::Network, line: 1, .. })), "{:?}", net.facts);
        assert!(net.facts.iter().any(|f| matches!(f.risk, Risk::CallSite { kind: CallKind::Process, .. })));
        assert!(net.facts.iter().any(|f| matches!(f.risk, Risk::NoneDetected { kind: CallKind::FileDelete })));
        assert!(by("src/lib.rs").facts.iter().any(|f| matches!(&f.risk, Risk::PublicApiChanged { removed, .. } if removed.len() == 1)));
        let t = by("tests/t.rs");
        assert!(t.facts.iter().any(|f| matches!(f.risk, Risk::TestsSkipped { .. })));
        assert!(t.facts.iter().any(|f| matches!(f.risk, Risk::AssertionsRemoved { before: 2, after: 1 })), "{:?}", t.facts);
        assert!(t.facts.iter().any(|f| matches!(f.risk, Risk::TestsChanged)));
        // moved code across files
        let a = by("src/a.rs");
        assert!(matches!(a.hunks[0].class, Class::MovedCode { .. }), "{:?}", a.hunks);
        assert!(matches!(by("src/b.rs").hunks[0].class, Class::MovedCode { .. }));
        // ordering: weakened tests and the sensitive path near the top, moved code last
        let top: Vec<&str> = r.order[..4].iter().map(|&i| r.files[i].rel.as_str()).collect();
        assert_eq!(top[0], "secrets/key.txt", "{top:?}");
        assert!(top.contains(&"tests/t.rs") && top.contains(&"Cargo.toml"), "{top:?}");
        let last = &r.files[*r.order.last().unwrap()];
        assert!(last.rel == "src/a.rs" || last.rel == "src/b.rs", "{}", last.rel);
        for f in &r.files {
            for w in f.facts.windows(2) {
                assert!(w[0].weight >= w[1].weight);
            }
        }
    }

    #[test]
    fn reviewed_state_is_keyed_to_content() {
        let mut st = ReviewState::default();
        let r1 = review(&ReviewInput { files: vec![change("a.txt", "a\nb\n", "a\nB\n")], ..Default::default() });
        assert_eq!(st.unread(&r1), 1);
        st.mark_reviewed(r1.files[0].hunks[0].key);
        assert_eq!(st.unread(&r1), 0);
        // same change computed again: same key, still read
        let again = review(&ReviewInput { files: vec![change("a.txt", "a\nb\n", "a\nB\n")], ..Default::default() });
        assert_eq!(st.unread(&again), 0);
        // a later edit to the hunk: unread again
        let r2 = review(&ReviewInput { files: vec![change("a.txt", "a\nb\n", "a\nBB\n")], ..Default::default() });
        assert_eq!(st.unread(&r2), 1);
    }

    #[test]
    fn manifests() {
        assert_eq!(dependencies("package.json", r#"{"dependencies":{"a":"1"},"devDependencies":{"b":"2"}}"#).unwrap().len(), 2);
        assert!(dependencies("requirements.txt", "# c\nrequests==2\n-e .\n").unwrap().contains("requests"));
        assert!(dependencies("go.mod", "module x\nrequire (\n\tgithub.com/a/b v1\n)\nrequire c.d/e v2\n").unwrap().contains("c.d/e"));
        assert!(dependencies("pyproject.toml", "[project]\ndependencies = [\"httpx>=1\", \"rich\"]\n").unwrap().contains("httpx"));
        assert!(dependencies("Cargo.toml", "[target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"\n").unwrap().contains("libc"));
        assert!(dependencies("README.md", "").is_none());
    }
}

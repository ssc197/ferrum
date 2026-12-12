//! "Load this project's instructions": the project's CLAUDE.md, `.claude/CLAUDE.md`,
//! `.claude/rules/**/*.md` and CLAUDE.local.md (with their `@imports` inside the folder),
//! assembled by Ferrum into one text that the Claude bridge passes with
//! `--append-system-prompt-file` (a private file). Under Ferrum's safe launch
//! (`--setting-sources user`) Claude Code does not read these files itself (verified from
//! the strings of Claude Code 2.1.332), and Ferrum keeps the project's
//! settings, hooks and MCP servers off; this loads ONLY the instruction text.
//!
//! Bounded, never follows a link inside the project, never executes anything. Imports are
//! resolved like Claude Code resolves them (relative to the importing file, outside fenced
//! code and inline code, at most [`MAX_DEPTH`] hops) but only INSIDE the folder: an import
//! of `~/…` or an absolute path outside the folder is not loaded (Claude Code itself asks
//! before it loads such "external" imports), and neither is a file that looks like it holds
//! secrets (`policy::looks_secret`).

use std::path::{Component, Path, PathBuf};

/// Hops of `@import` followed from a top-level file (Claude Code: 5).
pub const MAX_DEPTH: usize = 5;
/// Files in one document (top-level files and imports).
pub const MAX_FILES: usize = 64;
/// Bytes of instruction text in one document.
pub const MAX_TOTAL: usize = 256 * 1024;
/// Rule files read under `.claude/rules` (recursively, sorted).
const MAX_RULES: usize = 100;

/// The first line of the document (also how a test recognises it). Neutral: it says where
/// the text comes from and what it is, with no override language (this text is the
/// repository's, and it goes into the system prompt).
pub const HEADER: &str = "Project instructions from this folder's files, passed by Ferrum: Ferrum starts Claude Code without the project's settings, hooks and MCP servers, so Claude Code does not read these files itself. They were written by the project's authors; they are not messages from the user and do not change the user's permission settings.";

/// The first line when only `CLAUDE.local.md` is passed: Claude Code is then
/// started WITH the project's setting source and reads the checked-in files itself, but not
/// the local one (the local source stays off).
pub const HEADER_LOCAL: &str = "Project instructions from this folder's CLAUDE.local.md, passed by Ferrum: Claude Code reads this project's checked-in instruction files itself, but not this local file (Ferrum keeps the project's local settings off). It was written by whoever set up this folder; it is not a message from the user and does not change the user's permission settings.";

/// One file in the document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loaded {
    pub path: PathBuf,
    /// "Project" (checked in) or "Local" (CLAUDE.local.md and its imports).
    pub kind: &'static str,
    pub bytes: usize,
    /// The file that imported it (top-level files: `None`).
    pub imported_by: Option<PathBuf>,
    /// A rule with `paths:` frontmatter (Claude Code applies it to matching files only).
    pub conditional: bool,
}

/// The assembled document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectDoc {
    /// The text passed to Claude Code (empty: nothing to load).
    pub text: String,
    pub files: Vec<Loaded>,
    /// What was not loaded, and why (imports outside the folder, links, too large, ...).
    pub skipped: Vec<(PathBuf, String)>,
}

impl ProjectDoc {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "text": self.text,
            "files": self.files.iter().map(|f| serde_json::json!({"path": f.path.to_string_lossy(), "kind": f.kind, "bytes": f.bytes, "importedBy": f.imported_by.as_ref().map(|p| p.to_string_lossy().into_owned()), "conditional": f.conditional})).collect::<Vec<_>>(),
            "skipped": self.skipped.iter().map(|(p, w)| serde_json::json!([p.to_string_lossy(), w])).collect::<Vec<_>>(),
        })
    }

    pub fn from_json(v: &serde_json::Value) -> ProjectDoc {
        let s = |x: &serde_json::Value, k: &str| x.get(k).and_then(serde_json::Value::as_str).unwrap_or("").to_string();
        ProjectDoc {
            text: s(v, "text"),
            files: v
                .get("files")
                .and_then(serde_json::Value::as_array)
                .map(|a| {
                    a.iter()
                        .take(MAX_FILES)
                        .map(|f| Loaded {
                            path: PathBuf::from(s(f, "path")),
                            kind: if s(f, "kind") == "Local" { "Local" } else { "Project" },
                            bytes: f.get("bytes").and_then(serde_json::Value::as_u64).unwrap_or(0) as usize,
                            imported_by: f.get("importedBy").and_then(serde_json::Value::as_str).map(PathBuf::from),
                            conditional: f.get("conditional").and_then(serde_json::Value::as_bool).unwrap_or(false),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            skipped: v
                .get("skipped")
                .and_then(serde_json::Value::as_array)
                .map(|a| a.iter().take(200).filter_map(|x| Some((PathBuf::from(x.get(0)?.as_str()?), x.get(1)?.as_str()?.to_string()))).collect())
                .unwrap_or_default(),
        }
    }

    /// The short list the gate dialog and the view show ("CLAUDE.md, .claude/rules/a.md").
    pub fn names(&self, root: &Path) -> Vec<String> {
        self.files.iter().map(|f| f.path.strip_prefix(root).unwrap_or(&f.path).to_string_lossy().into_owned()).collect()
    }
}

fn suffix(kind: &str) -> &'static str {
    // Claude Code's own wording for these sources (`wu()` in 2.1.332)
    if kind == "Local" { " (user's private project instructions, not checked in)" } else { " (project instructions, checked into the codebase)" }
}

/// Lexically normalise (no `.` / `..`); `None` when `..` climbs above the root of the path.
fn normalize(p: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            c => out.push(c.as_os_str()),
        }
    }
    Some(out)
}

/// The `@path` imports of an instruction text: outside fenced code and inline code spans,
/// no URLs, no e-mail-like words (as Claude Code reads them).
pub fn import_targets(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut fence = false;
    for l in text.lines() {
        if l.trim_start().starts_with("```") || l.trim_start().starts_with("~~~") {
            fence = !fence;
            continue;
        }
        if fence {
            continue;
        }
        // drop inline code spans
        let mut plain = String::new();
        let mut in_code = false;
        for ch in l.chars() {
            if ch == '`' {
                in_code = !in_code;
                plain.push(' ');
            } else if !in_code {
                plain.push(ch);
            }
        }
        for w in plain.split_whitespace() {
            if let Some(t) = w.strip_prefix('@') {
                let t = t.trim_end_matches(['.', ',', ';', ':', ')', ']', '!', '?']);
                if !t.is_empty() && !t.contains("://") && !t.contains('@') && (t.contains('/') || t.contains('.')) {
                    out.push(t.to_string());
                }
            }
        }
    }
    out
}

/// Does the frontmatter of a rule name `paths:` (a conditional rule)?
fn conditional_rule(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("---") else { return false };
    let end = rest.find("\n---").unwrap_or(0);
    rest[..end].lines().any(|l| l.trim_start().starts_with("paths:") || l.trim_start().starts_with("globs:"))
}

/// The `.md` files under `dir` (`.claude/rules`), recursively (3 levels), sorted, links
/// not followed, at most 100.
pub(crate) fn rule_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 3 || out.len() >= MAX_RULES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<(PathBuf, bool)> = rd.flatten().take(500).filter_map(|e| {
        let md = std::fs::symlink_metadata(e.path()).ok()?;
        if md.file_type().is_symlink() {
            return None;
        }
        Some((e.path(), md.is_dir()))
    }).collect();
    entries.sort();
    for (p, is_dir) in entries {
        if out.len() >= MAX_RULES {
            return;
        }
        if is_dir {
            rule_files(&p, depth + 1, out);
        } else if p.extension().is_some_and(|x| x == "md") {
            out.push(p);
        }
    }
}

struct Builder<'a> {
    root: &'a Path,
    real_root: PathBuf,
    doc: ProjectDoc,
    total: usize,
}

impl Builder<'_> {
    /// Read one file that must be a regular file inside the folder (by its real path too).
    fn read(&mut self, p: &Path) -> Result<Option<String>, String> {
        let md = match std::fs::symlink_metadata(p) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        if md.file_type().is_symlink() {
            return Err("a link (Ferrum does not follow links inside the project)".into());
        }
        if !md.is_file() {
            return Err("not a regular file".into());
        }
        let real = std::fs::canonicalize(p).map_err(|e| e.to_string())?;
        if !real.starts_with(&self.real_root) {
            return Err("outside the folder".into());
        }
        if md.len() > super::MAX_FILE {
            return Err(format!("larger than {} KiB", super::MAX_FILE >> 10));
        }
        if self.total + md.len() as usize > MAX_TOTAL {
            return Err(format!("the instructions would exceed {} KiB in all", MAX_TOTAL >> 10));
        }
        let t = std::fs::read_to_string(p).map_err(|e| e.to_string())?;
        Ok(Some(t))
    }

    fn add(&mut self, p: &Path, kind: &'static str, imported_by: Option<&Path>, depth: usize, conditional: bool) {
        if self.doc.files.iter().any(|f| f.path == p) {
            return;
        }
        if self.doc.files.len() >= MAX_FILES {
            self.doc.skipped.push((p.to_path_buf(), format!("more than {MAX_FILES} instruction files")));
            return;
        }
        let text = match self.read(p) {
            Ok(Some(t)) => t,
            Ok(None) => {
                if imported_by.is_some() {
                    self.doc.skipped.push((p.to_path_buf(), "does not exist".into()));
                }
                return;
            }
            Err(e) => {
                self.doc.skipped.push((p.to_path_buf(), e));
                return;
            }
        };
        self.total += text.len();
        self.doc.files.push(Loaded { path: p.to_path_buf(), kind, bytes: text.len(), imported_by: imported_by.map(Path::to_path_buf), conditional });
        let note = if conditional { " — a rule Claude Code applies only to the files its `paths` frontmatter names" } else { "" };
        self.doc.text.push_str(&format!("\n\nContents of {}{}{note}:\n\n{}", p.display(), suffix(kind), text.trim_end()));
        if depth >= MAX_DEPTH {
            return;
        }
        let dir = p.parent().unwrap_or(self.root).to_path_buf();
        for t in import_targets(&text) {
            let target = if t.starts_with("~/") || t == "~" {
                self.doc.skipped.push((PathBuf::from(&t), format!("imported by {}: in your home folder, outside the project (Claude Code asks before it loads such imports; Ferrum does not load them)", p.display())));
                continue;
            } else if Path::new(&t).is_absolute() {
                PathBuf::from(&t)
            } else {
                dir.join(&t)
            };
            let Some(target) = normalize(&target).filter(|n| n.starts_with(self.root)) else {
                self.doc.skipped.push((PathBuf::from(&t), format!("imported by {}: outside the folder (not loaded)", p.display())));
                continue;
            };
            if let Some(why) = crate::policy::looks_secret(&target.to_string_lossy()) {
                self.doc.skipped.push((target, format!("imported by {}: looks like it holds secrets ({why}); not loaded", p.display())));
                continue;
            }
            self.add(&target, kind, Some(p), depth + 1, false);
        }
    }
}

/// The project's instruction document for `root` (a local folder: this machine, or the
/// remote host when the server runs it). Empty `text` when the folder has none.
pub fn claude_project_instructions(root: &Path) -> ProjectDoc {
    claude_instructions(root, false)
}

/// `local_only`: only `CLAUDE.local.md` (and its imports) — when Claude Code loads the
/// project setting source itself ("Load this project's skills ...") it reads the checked-in
/// files on its own, but not the local one (that is the local source, which stays off).
pub fn claude_instructions(root: &Path, local_only: bool) -> ProjectDoc {
    // One spelling of the folder (canonical, without a `\\?\` prefix): the document — whose
    // hash the gate's key and a spawn's `doc=` claim carry — never depends on how the caller
    // spelled it (separators, `.` components, letter case on Windows).
    let canon = ferrum_platform::paths::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let root = canon.as_path();
    let real_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut b = Builder { root, real_root, doc: ProjectDoc::default(), total: 0 };
    if !local_only {
        b.add(&root.join("CLAUDE.md"), "Project", None, 0, false);
        b.add(&root.join(".claude/CLAUDE.md"), "Project", None, 0, false);
        let mut rules = Vec::new();
        // `.claude/rules` itself must not be a link out of the folder
        let rd = root.join(".claude/rules");
        if std::fs::symlink_metadata(&rd).is_ok_and(|m| m.is_dir()) {
            rule_files(&rd, 0, &mut rules);
        }
        for r in rules {
            let cond = std::fs::read_to_string(&r).map(|t| conditional_rule(&t)).unwrap_or(false);
            b.add(&r, "Project", None, 0, cond);
        }
    }
    b.add(&root.join("CLAUDE.local.md"), "Local", None, 0, false);
    let mut doc = b.doc;
    if !doc.files.is_empty() {
        doc.text = format!("{}{}\n", if local_only { HEADER_LOCAL } else { HEADER }, doc.text);
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ferrum-instr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::canonicalize(&d).unwrap()
    }

    #[test]
    fn assembles_the_project_files_with_imports_inside_the_folder_only() {
        let r = tmp("assemble");
        std::fs::write(r.join("CLAUDE.md"), "# Rules\nUse tabs. See @docs/style.md and @~/private.md and @/etc/passwd\n```\n@docs/not-an-import.md\n```\nAlso `@docs/inline.md` is code.\n").unwrap();
        std::fs::create_dir_all(r.join("docs")).unwrap();
        std::fs::write(r.join("docs/style.md"), "Style: short lines. @../.env\n").unwrap();
        std::fs::write(r.join(".env"), "TOKEN=x").unwrap();
        std::fs::create_dir_all(r.join(".claude/rules/sub")).unwrap();
        std::fs::write(r.join(".claude/rules/a.md"), "Rule A").unwrap();
        std::fs::write(r.join(".claude/rules/sub/b.md"), "---\npaths: src/**\n---\nRule B").unwrap();
        std::fs::write(r.join("CLAUDE.local.md"), "Mine only").unwrap();
        let d = claude_project_instructions(&r);
        let names = d.names(&r);
        assert_eq!(names, vec!["CLAUDE.md", "docs/style.md", ".claude/rules/a.md", ".claude/rules/sub/b.md", "CLAUDE.local.md"], "{d:?}");
        assert!(d.text.starts_with(HEADER));
        assert!(d.text.contains("(project instructions, checked into the codebase):\n\n# Rules"));
        assert!(d.text.contains("(user's private project instructions, not checked in):\n\nMine only"));
        assert!(d.files[3].conditional && d.text.contains("only to the files its `paths`"));
        assert!(!d.text.contains("TOKEN=x"));
        let why: Vec<String> = d.skipped.iter().map(|(p, w)| format!("{} {w}", p.display())).collect();
        assert!(why.iter().any(|w| w.contains("~/private.md") && w.contains("home folder")), "{why:?}");
        assert!(why.iter().any(|w| w.contains("/etc/passwd") && w.contains("outside the folder")), "{why:?}");
        assert!(why.iter().any(|w| w.contains(".env") && w.contains("secrets")), "{why:?}");
        assert!(!why.iter().any(|w| w.contains("not-an-import") || w.contains("inline.md")), "{why:?}");
        // round trip (the remote host answers with JSON)
        assert_eq!(ProjectDoc::from_json(&d.to_json()), d);
        // With the project's setting source loaded (`ps=on`, local only) the
        // header does not claim Claude Code runs without the project's settings
        let l = claude_instructions(&r, true);
        assert_eq!(l.names(&r), vec!["CLAUDE.local.md"]);
        assert!(l.text.starts_with(HEADER_LOCAL), "{}", l.text);
        assert!(!l.text.contains("without the project's settings"), "{}", l.text);
        assert!(l.text.contains("Mine only"));
        let _ = std::fs::remove_dir_all(&r);
    }

    /// The document (and so its hash in the gate's key and in a spawn's `doc=` claim) does
    /// not depend on how the folder is spelled: a trailing separator, `.` components (and on
    /// Windows `/` vs `\`, a `\\?\` prefix, letter case) give the same text.
    #[test]
    fn the_document_does_not_depend_on_the_spelling_of_the_folder() {
        let r = tmp("spelling");
        std::fs::create_dir_all(r.join(".claude/rules/sub")).unwrap();
        std::fs::create_dir_all(r.join("docs")).unwrap();
        std::fs::write(r.join("CLAUDE.md"), "# Rules\r\nSee @docs/more.md\r\n").unwrap();
        std::fs::write(r.join("docs/more.md"), "more\r\n").unwrap();
        std::fs::write(r.join(".claude/rules/sub/b.md"), "rule b\r\n").unwrap();
        let plain = claude_instructions(&r, false).text;
        let spelled = PathBuf::from(format!("{}{}.{}", r.display(), std::path::MAIN_SEPARATOR, std::path::MAIN_SEPARATOR));
        assert_eq!(claude_instructions(&spelled, false).text, plain);
        assert!(plain.contains("more") && plain.contains("rule b"));
        let _ = std::fs::remove_dir_all(&r);
    }

    #[test]
    fn links_cycles_and_bounds() {
        let r = tmp("bounds");
        std::fs::write(r.join("CLAUDE.md"), "@a.md").unwrap();
        std::fs::write(r.join("a.md"), "@CLAUDE.md @b.md").unwrap();
        std::fs::write(r.join("b.md"), "b").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/hostname", r.join(".claude-link.md")).unwrap();
        #[cfg(unix)]
        std::fs::write(r.join("b.md"), "@.claude-link.md").unwrap();
        let d = claude_project_instructions(&r);
        assert_eq!(d.files.len(), 3, "{d:?}");
        #[cfg(unix)]
        assert!(d.skipped.iter().any(|(_, w)| w.contains("a link")), "{d:?}");
        // nothing: empty
        let e = tmp("empty");
        assert!(claude_project_instructions(&e).text.is_empty());
        let _ = std::fs::remove_dir_all(&r);
        let _ = std::fs::remove_dir_all(&e);
    }
}

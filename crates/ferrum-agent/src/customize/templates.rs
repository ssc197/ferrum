//! New skill / slash command / subagent files (Claude Code's documented formats: a skill is
//! a folder with `SKILL.md` whose frontmatter has `name` and `description`; a command is a
//! Markdown file whose name is the command, with optional `description` / `argument-hint` /
//! `allowed-tools` frontmatter and `$ARGUMENTS` in the body; a subagent is a Markdown file
//! with `name`, `description` (required) and optional `tools` / `model`, the body being its
//! system prompt).

use super::{Scope, Section};
use std::path::{Path, PathBuf};

/// A name usable as a file / folder name and as the `name` field.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') && !n.starts_with('-')
}

/// Where the new file goes: `<base>/skills/<name>/SKILL.md`, `<base>/commands/<name>.md`,
/// `<base>/agents/<name>.md`; `base` is `~/.claude` (User) or `<root>/.claude` (Project).
pub fn path_for(section: Section, base: &Path, name: &str) -> Option<PathBuf> {
    Some(match section {
        Section::Skills => base.join("skills").join(name).join("SKILL.md"),
        Section::Commands => base.join("commands").join(format!("{name}.md")),
        Section::Subagents => base.join("agents").join(format!("{name}.md")),
        _ => return None,
    })
}

pub fn text_for(section: Section, name: &str, description: &str) -> String {
    let d = if description.trim().is_empty() { "Describe when Claude should use this" } else { description.trim() };
    let d = d.replace('\n', " ");
    match section {
        Section::Skills => format!(
            "---\nname: {name}\ndescription: {d}\n---\n\n# {name}\n\n## When to use\n\nDescribe the situations this skill is for.\n\n## Instructions\n\n1. First step.\n2. Second step.\n\n## Examples\n\nShow an example input and the expected result.\n"
        ),
        Section::Commands => format!("---\ndescription: {d}\nargument-hint: [arguments]\n---\n\nDescribe what Claude should do. The arguments are: $ARGUMENTS\n"),
        Section::Subagents => format!(
            "---\nname: {name}\ndescription: {d}\ntools: Read, Grep, Glob\n---\n\nYou are a specialised assistant. Describe its role, how it works and what it returns.\n"
        ),
        _ => String::new(),
    }
}

/// The base folder of a scope.
pub fn base_for(scope: Scope, claude_dir: &Path, root: Option<&Path>) -> Option<PathBuf> {
    match scope {
        Scope::User => Some(claude_dir.to_path_buf()),
        Scope::Project | Scope::Local => root.map(|r| r.join(".claude")),
    }
}

/// `CLAUDE.md` for a project that has none.
pub fn claude_md() -> &'static str {
    "# Project instructions\n\nDescribe the project, how to build and test it, and the conventions Claude should follow.\n\n## Build and test\n\n- Build: \n- Test: \n\n## Conventions\n\n- \n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::customize::frontmatter;

    #[test]
    fn templates_have_valid_frontmatter() {
        for s in [Section::Skills, Section::Subagents] {
            let t = text_for(s, "pdf-tools", "Fill PDF forms");
            assert!(frontmatter::parse(&t).diagnostics(&["name", "description"]).is_empty(), "{t}");
        }
        let c = text_for(Section::Commands, "review", "");
        assert!(frontmatter::parse(&c).diagnostics(&[]).is_empty() && c.contains("$ARGUMENTS"));
        assert_eq!(path_for(Section::Skills, Path::new("/h/.claude"), "a").unwrap(), Path::new("/h/.claude/skills/a/SKILL.md"));
        assert!(!valid_name("Bad Name") && !valid_name("../x") && valid_name("my-skill2"));
    }
}

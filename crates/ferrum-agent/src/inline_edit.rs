//! Inline edit (Ctrl+I) through a hosted agent session.
//!
//! Ferrum has no model of its own and stores no API key (it uses the user's own Claude
//! Code login"), so an inline edit is a short prompt turn in a dedicated session
//! ([`crate::runtime::Purpose::InlineEdit`]: every tool permission is rejected and every
//! write / command refused, so the agent can only answer with text). The editor builds
//! the prompt from the selection, the instruction and a bounded excerpt around it; the
//! answer must be one fenced code block, which becomes a proposed replacement shown as a
//! diff (accept / reject in the app). The reply is untrusted text: it is only ever
//! offered as a replacement of the selection the user made, never applied elsewhere.
//!
//! Measured feasibility.

use std::ops::Range;

/// Session system prompt for inline-edit sessions (agents that support `systemPrompt`).
pub const SYSTEM_NOTE: &str = "You are an inline code editing assistant inside the Ferrum editor. Never use tools. Reply with exactly one fenced code block that contains only the replacement for the selected code, nothing else.";

/// Context lines kept above and below the selection.
pub const CONTEXT_LINES: usize = 40;
/// Largest selection sent.
pub const MAX_SELECTION_BYTES: usize = 64 * 1024;

/// An inline-edit request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineRequest<'a> {
    pub path: &'a str,
    pub language: &'a str,
    pub text: &'a str,
    /// Byte range of the selection (on char boundaries).
    pub selection: Range<usize>,
    pub instruction: &'a str,
}

/// Build the prompt text. Errors when the selection is too large or invalid.
pub fn build_prompt(r: &InlineRequest<'_>) -> Result<String, String> {
    let s = &r.selection;
    if s.start > s.end || s.end > r.text.len() || !r.text.is_char_boundary(s.start) || !r.text.is_char_boundary(s.end) {
        return Err("invalid selection".into());
    }
    if s.end - s.start > MAX_SELECTION_BYTES {
        return Err(format!("the selection is larger than {} KB", MAX_SELECTION_BYTES / 1024));
    }
    let before = &r.text[..s.start];
    let after = &r.text[s.end..];
    let before_ctx: Vec<&str> = before.rsplit('\n').take(CONTEXT_LINES + 1).collect::<Vec<_>>().into_iter().rev().collect();
    let after_ctx: Vec<&str> = after.split('\n').take(CONTEXT_LINES + 1).collect();
    let fence = fence_for(r.text);
    Ok(format!(
        "Rewrite the selected code in `{path}` ({lang}) according to the instruction. Do not use any tools. \
Reply with exactly one fenced code block containing only the replacement for the selection.\n\n\
Instruction: {instr}\n\n\
Code before the selection:\n{fence}{lang}\n{bc}\n{fence}\n\n\
Selection:\n{fence}{lang}\n{sel}\n{fence}\n\n\
Code after the selection:\n{fence}{lang}\n{ac}\n{fence}\n",
        path = r.path,
        lang = r.language,
        instr = r.instruction.trim(),
        bc = before_ctx.join("\n"),
        sel = &r.text[s.clone()],
        ac = after_ctx.join("\n"),
    ))
}

/// A fence longer than any backtick run in the text.
fn fence_for(text: &str) -> String {
    let mut longest = 0;
    let mut cur = 0;
    for c in text.chars() {
        if c == '`' {
            cur += 1;
            longest = longest.max(cur);
        } else {
            cur = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

/// The replacement in a reply: the content of the first fenced code block (any fence of
/// three or more backticks / tildes). `None` when the reply has no complete block.
pub fn extract_replacement(reply: &str) -> Option<String> {
    let lines: Vec<&str> = reply.split('\n').collect();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i].trim_start();
        let ch = l.chars().next().unwrap_or(' ');
        if ch == '`' || ch == '~' {
            let n = l.chars().take_while(|&c| c == ch).count();
            if n >= 3 {
                let close: String = std::iter::repeat_n(ch, n).collect();
                let body_start = i + 1;
                let mut j = body_start;
                while j < lines.len() {
                    let t = lines[j].trim();
                    if t.starts_with(&close) && t.chars().all(|c| c == ch) {
                        return Some(lines[body_start..j].join("\n"));
                    }
                    j += 1;
                }
                return None;
            }
        }
        i += 1;
    }
    None
}

/// Proposed edit: the selection replaced by the reply's block, as minimal edits relative
/// to the whole text (so accepting keeps attribution of untouched chars). The selection's
/// trailing newline is preserved when the block dropped it.
pub fn proposal(text: &str, selection: Range<usize>, replacement: &str) -> Vec<(Range<usize>, String)> {
    let sel = &text[selection.clone()];
    let mut rep = replacement.to_string();
    if sel.ends_with('\n') && !rep.ends_with('\n') {
        rep.push('\n');
    }
    crate::diff::minimal_edits(sel, &rep).into_iter().map(|(r, t)| (r.start + selection.start..r.end + selection.start, t)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_and_reply() {
        let text = "fn a() {}\nfn b() {\n    1\n}\nfn c() {}\n";
        let sel = text.find("fn b").unwrap()..text.find("fn c").unwrap();
        let p = build_prompt(&InlineRequest { path: "x.rs", language: "rust", text, selection: sel.clone(), instruction: "return 2" }).unwrap();
        assert!(p.contains("Instruction: return 2") && p.contains("fn b() {\n    1\n}"));
        let reply = "Sure:\n```rust\nfn b() {\n    2\n}\n```\nDone.";
        let r = extract_replacement(reply).unwrap();
        assert_eq!(r, "fn b() {\n    2\n}");
        let edits = proposal(text, sel, &r);
        let out = crate::diff::apply(text, &edits);
        assert_eq!(out, "fn a() {}\nfn b() {\n    2\n}\nfn c() {}\n");
        assert_eq!(edits.len(), 1);
        assert!(extract_replacement("no block").is_none());
        assert!(extract_replacement("```\nunterminated").is_none());
        assert_eq!(extract_replacement("~~~~\na\n~~~~").unwrap(), "a");
        #[allow(clippy::reversed_empty_ranges)]
        let bad = 3..1;
        assert!(build_prompt(&InlineRequest { path: "x", language: "", text, selection: bad, instruction: "" }).is_err());
    }

    #[test]
    fn fence_outgrows_backticks_in_code() {
        let text = "let s = \"````\";\n";
        let p = build_prompt(&InlineRequest { path: "x.rs", language: "rust", text, selection: 0..text.len(), instruction: "x" }).unwrap();
        assert!(p.contains("`````rust"));
    }
}

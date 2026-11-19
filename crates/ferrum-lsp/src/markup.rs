//! Extract displayable text from hover / documentation payloads.

use lsp_types::{
    Documentation, Hover, HoverContents, MarkedString, MarkupContent, MarkupKind,
};

/// Rendered text plus whether it should be interpreted as Markdown.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RenderedText {
    pub value: String,
    pub is_markdown: bool,
}

impl RenderedText {
    pub fn is_empty(&self) -> bool {
        self.value.trim().is_empty()
    }
}

fn marked_string(m: &MarkedString) -> String {
    match m {
        MarkedString::String(s) => s.clone(),
        MarkedString::LanguageString(ls) => format!("```{}\n{}\n```", ls.language, ls.value),
    }
}

pub fn markup_text(m: &MarkupContent) -> RenderedText {
    RenderedText { value: m.value.clone(), is_markdown: m.kind == MarkupKind::Markdown }
}

/// Hover contents → text. Legacy `MarkedString`s are always Markdown
/// (language strings become fenced code blocks). Multiple parts are joined
/// with blank lines.
pub fn hover_text(h: &Hover) -> RenderedText {
    match &h.contents {
        HoverContents::Scalar(s) => RenderedText { value: marked_string(s), is_markdown: true },
        HoverContents::Array(v) => RenderedText {
            value: v.iter().map(marked_string).filter(|s| !s.trim().is_empty()).collect::<Vec<_>>().join("\n\n"),
            is_markdown: true,
        },
        HoverContents::Markup(m) => markup_text(m),
    }
}

pub fn documentation_text(d: &Documentation) -> RenderedText {
    match d {
        Documentation::String(s) => RenderedText { value: s.clone(), is_markdown: false },
        Documentation::MarkupContent(m) => markup_text(m),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::LanguageString;

    #[test]
    fn markup_kinds() {
        let h = Hover {
            contents: HoverContents::Markup(MarkupContent { kind: MarkupKind::PlainText, value: "x".into() }),
            range: None,
        };
        assert_eq!(hover_text(&h), RenderedText { value: "x".into(), is_markdown: false });
        let h = Hover {
            contents: HoverContents::Markup(MarkupContent { kind: MarkupKind::Markdown, value: "**x**".into() }),
            range: None,
        };
        assert!(hover_text(&h).is_markdown);
    }

    #[test]
    fn legacy_marked_strings() {
        let h = Hover {
            contents: HoverContents::Array(vec![
                MarkedString::LanguageString(LanguageString { language: "rust".into(), value: "fn a()".into() }),
                MarkedString::String("docs".into()),
                MarkedString::String("  ".into()),
            ]),
            range: None,
        };
        let t = hover_text(&h);
        assert_eq!(t.value, "```rust\nfn a()\n```\n\ndocs");
        assert!(t.is_markdown);
    }

    #[test]
    fn documentation() {
        let t = documentation_text(&Documentation::String("d".into()));
        assert!(!t.is_markdown && t.value == "d");
    }
}

//! File-type marks: a 6 x 6 square before a file's name in the
//! explorer, quick open and the search view, coloured by group (`ferrum.fileMark.<group>`).
//! The mark is an addition to the name, never the only cue.

/// The colour group of a file. `name()` is the theme key suffix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkGroup {
    Rust,
    Config,
    Script,
    Typed,
    Dynamic,
    Systems,
    Web,
    Docs,
    Data,
    Media,
    Other,
}

impl MarkGroup {
    pub const ALL: [MarkGroup; 11] = [
        MarkGroup::Rust,
        MarkGroup::Config,
        MarkGroup::Script,
        MarkGroup::Typed,
        MarkGroup::Dynamic,
        MarkGroup::Systems,
        MarkGroup::Web,
        MarkGroup::Docs,
        MarkGroup::Data,
        MarkGroup::Media,
        MarkGroup::Other,
    ];

    pub fn name(self) -> &'static str {
        match self {
            MarkGroup::Rust => "rust",
            MarkGroup::Config => "config",
            MarkGroup::Script => "script",
            MarkGroup::Typed => "typed",
            MarkGroup::Dynamic => "dynamic",
            MarkGroup::Systems => "systems",
            MarkGroup::Web => "web",
            MarkGroup::Docs => "docs",
            MarkGroup::Data => "data",
            MarkGroup::Media => "media",
            MarkGroup::Other => "other",
        }
    }

    /// Index into `MarkGroup::ALL` (and the theme's cached colours).
    pub fn index(self) -> usize {
        self as usize
    }
}

/// The group of a file `name` (no directory), by file name first, then extension, then
/// the language id.
pub fn group(name: &str, language_id: Option<&str>) -> MarkGroup {
    let lower = name.to_ascii_lowercase();
    // Whole names.
    match lower.as_str() {
        "cargo.lock" => return MarkGroup::Config,
        "makefile" | "gnumakefile" | "dockerfile" | "justfile" => return MarkGroup::Dynamic,
        _ => {}
    }
    if lower.starts_with("license") || lower.starts_with("licence") || lower.starts_with("readme") {
        return MarkGroup::Docs;
    }
    if lower.starts_with(".env") || lower == ".editorconfig" {
        return MarkGroup::Config;
    }
    let ext = match lower.rsplit_once('.') {
        Some((stem, e)) if !stem.is_empty() => Some(e),
        _ => None,
    };
    if let Some(g) = ext.and_then(by_extension) {
        return g;
    }
    if let Some(g) = language_id.and_then(by_language) {
        return g;
    }
    // Dotfiles without a better match (`.gitignore`, `.rustfmt.toml` matched above).
    if lower.starts_with('.') {
        return MarkGroup::Config;
    }
    MarkGroup::Other
}

fn by_extension(e: &str) -> Option<MarkGroup> {
    Some(match e {
        "rs" => MarkGroup::Rust,
        "toml" | "yaml" | "yml" | "json" | "jsonc" | "ini" | "cfg" | "conf" | "lock" | "env" | "editorconfig" => MarkGroup::Config,
        "js" | "mjs" | "cjs" | "jsx" => MarkGroup::Script,
        "ts" | "tsx" | "go" | "dart" | "swift" => MarkGroup::Typed,
        "py" | "rb" | "sh" | "bash" | "zsh" | "fish" | "ps1" | "lua" => MarkGroup::Dynamic,
        "c" | "h" | "cc" | "cpp" | "hpp" | "cs" | "java" | "kt" | "zig" => MarkGroup::Systems,
        "html" | "htm" | "css" | "scss" | "less" | "vue" | "svelte" => MarkGroup::Web,
        "md" | "mdx" | "txt" | "rst" | "adoc" => MarkGroup::Docs,
        "sql" | "csv" | "tsv" | "xml" | "proto" | "graphql" => MarkGroup::Data,
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "ico" | "webp" | "svg" | "tif" | "tiff" | "avif" | "ttf" | "otf" | "woff" | "woff2"
        | "mp3" | "wav" | "ogg" | "flac" | "m4a" | "mp4" | "mkv" | "mov" | "webm" | "avi" | "zip" | "tar" | "gz" | "tgz" | "bz2"
        | "xz" | "zst" | "7z" | "rar" | "jar" | "exe" | "dll" | "so" | "dylib" | "a" | "o" | "bin" | "wasm" | "pdf" => MarkGroup::Media,
        _ => return None,
    })
}

fn by_language(id: &str) -> Option<MarkGroup> {
    Some(match id {
        "rust" => MarkGroup::Rust,
        "toml" | "yaml" | "json" | "jsonc" | "ini" | "properties" | "dotenv" => MarkGroup::Config,
        "javascript" | "javascriptreact" => MarkGroup::Script,
        "typescript" | "typescriptreact" | "go" | "dart" | "swift" => MarkGroup::Typed,
        "python" | "ruby" | "shellscript" | "fish" | "powershell" | "lua" | "makefile" | "dockerfile" => MarkGroup::Dynamic,
        "c" | "cpp" | "csharp" | "java" | "kotlin" | "zig" => MarkGroup::Systems,
        "html" | "css" | "scss" | "less" | "vue" | "svelte" => MarkGroup::Web,
        "markdown" | "plaintext" | "restructuredtext" | "asciidoc" => MarkGroup::Docs,
        "sql" | "csv" | "xml" | "proto" | "graphql" => MarkGroup::Data,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use MarkGroup::*;

    /// Every row of the table.
    #[test]
    fn groups_follow_the_design_table() {
        let table: &[(MarkGroup, &[&str])] = &[
            (Rust, &["main.rs", "LIB.RS"]),
            (
                Config,
                &[
                    "Cargo.toml", "a.yaml", "b.yml", "c.json", "d.jsonc", "e.ini", "f.cfg", "g.conf", "yarn.lock", ".env",
                    ".env.local", ".editorconfig", "Cargo.lock", ".gitignore", ".prettierrc",
                ],
            ),
            (Script, &["a.js", "b.mjs", "c.cjs", "d.jsx"]),
            (Typed, &["a.ts", "b.tsx", "c.go", "d.dart", "e.swift"]),
            (
                Dynamic,
                &["a.py", "b.rb", "c.sh", "d.bash", "e.zsh", "f.fish", "g.ps1", "h.lua", "Makefile", "Dockerfile", "justfile"],
            ),
            (Systems, &["a.c", "a.h", "a.cc", "a.cpp", "a.hpp", "a.cs", "A.java", "a.kt", "a.zig"]),
            (Web, &["a.html", "a.htm", "a.css", "a.scss", "a.less", "a.vue", "a.svelte"]),
            (Docs, &["a.md", "a.mdx", "a.txt", "a.rst", "a.adoc", "LICENSE", "LICENSE-MIT", "README", "README.md"]),
            (Data, &["a.sql", "a.csv", "a.tsv", "a.xml", "a.proto", "a.graphql"]),
            (Media, &["a.png", "a.jpg", "a.svg", "a.ttf", "a.woff2", "a.mp3", "a.mp4", "a.zip", "a.tar", "a.gz", "a.exe", "a.wasm"]),
            (Other, &["notes", "a.xyz", "data.bin2"]),
        ];
        for (g, names) in table {
            for n in *names {
                assert_eq!(group(n, None), *g, "{n}");
            }
        }
    }

    #[test]
    fn language_id_is_the_last_resort() {
        assert_eq!(group("build", Some("python")), Dynamic);
        assert_eq!(group("a.rs", Some("python")), Rust, "the extension wins");
        assert_eq!(group("notes", Some("unknown")), Other);
    }

    #[test]
    fn names_are_the_theme_suffixes() {
        let names: Vec<&str> = MarkGroup::ALL.iter().map(|g| g.name()).collect();
        assert_eq!(names, crate::theme::FILE_MARK_GROUPS);
        for (i, g) in MarkGroup::ALL.iter().enumerate() {
            assert_eq!(g.index(), i);
        }
    }
}

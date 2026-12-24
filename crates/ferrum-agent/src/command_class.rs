//! Command risk classification: syntactic, conservative, and
//! honest about what it cannot tell.
//!
//! * Reported shell lines (`rawInput.command` of Claude Code / Codex) are LEXED (POSIX
//!   quoting: `'…'`, `"…"`, `\`, `$'…'`; comments; operators; redirections; here-documents;
//!   substitutions), not scanned for metacharacters: quotes, globs and a `#` inside quotes
//!   are plain arguments. What depends on the shell at run time (substitutions, expansions,
//!   lists, pipes, redirections, leading assignments, several lines, subshells) makes the
//!   line a "Dangerous: shell line"; every simple command is then classified on its own.
//! * Wrapper programs (`env`, `nice`, `timeout`, `nohup`, `command`, `setsid`, `exec`,
//!   `time`, `stdbuf`, `ionice`, `busybox`, `sudo`, `doas`, `xargs`, `find -exec`,
//!   `sh|bash|zsh -c`, `cmd /c`, `powershell -Command`) are unwrapped and the inner command
//!   is classified too.
//! * Writes (cp / mv / install / ln / tee / dd of= / redirections) to absolute, `~`,
//!   `~user` or `..` targets outside the folder are dangerous; so are Git configuration
//!   injection (`git -c`, `--config-env`, `--exec-path`) and Git run on another repository
//!   (`-C`, `--git-dir`, `--work-tree` outside the folder).
//! * Three honest levels per command: a KNOWN read-only / build / test command
//!   ([`KNOWN`], and the programs handled below when nothing risky is found) gives no fact;
//!   a program Ferrum does not know gives a neutral "Not known to Ferrum: … runs a program
//!   Ferrum does not know" (it is not called safe, and not called dangerous); "Dangerous"
//!   is reserved for what is known to be destructive, writes outside the folder, runs code
//!   Ferrum cannot inspect that plainly deletes / writes / runs programs / connects (inline
//!   interpreter code with such words, `awk` `system()`, an interpreter reading its program
//!   from its input: `curl … | python3`), joins a program to a connection (`nc -e`,
//!   `socat exec:`, `/dev/tcp`), sends a file from outside the folder or one that looks like
//!   a secret to another host (`scp`, `rsync host:`, `curl -F @` / `-d @` / `-T`), installs
//!   outside the folder (`npm -g`, `cargo install`, `pip --user`, `go install`, system
//!   package managers), or depends on the shell. Other inline code is "not known" (code
//!   Ferrum cannot inspect, neutral). `xargs` running a read-only program, the build / test
//!   sub-commands of known tools (`cargo nextest`), `bundle exec <known>` and the project's
//!   build wrappers (`./gradlew`, `./mvnw`: like the tool they wrap, which runs project code
//!   anyway) give no fact. A line of known commands joined by `;`, `&&`, `||`, `|` with redirections only
//!   to `/dev/null` or between descriptors (`2>&1`) is not a "shell line" (what runs is
//!   exactly its segments: `cd x && cargo test 2>&1 | tail -20`).
//! * What Ferrum cannot tell (the program name is computed at run time, control
//!   structures, here-documents, encoded PowerShell, a program file from the folder, input
//!   it cannot parse) is "Unknown: Ferrum could not classify this command (…)". Callers
//!   treat Unknown like Dangerous.

use std::path::{Component, Path, PathBuf};

/// Where a command runs: the folder(s), the user's home (for `~`), the working directory.
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    pub roots: Vec<PathBuf>,
    pub home: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
}

/// One risk of a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Risk {
    Dangerous(String),
    Network(String),
    /// Ferrum could not tell what runs (the text says why).
    Unknown(String),
    /// A program Ferrum does not know (neither in [`KNOWN`] nor handled): what it does is
    /// up to it. Neutral: not "safe", not "dangerous".
    Unfamiliar(String),
}

/// The text of an Unfamiliar risk.
pub const NOT_KNOWN: &str = "Not known to Ferrum";

/// Read-only, build and test programs Ferrum knows (no fact when nothing else is found).
pub const KNOWN: &[&str] = &[
    "ls", "dir", "cat", "head", "tail", "wc", "grep", "egrep", "fgrep", "rg", "ag", "ack", "echo", "printf", "pwd", "cd", "true", "false", "test", "[", "which",
    "where", "type", "file", "stat", "du", "df", "sort", "uniq", "cut", "tr", "diff", "cmp", "comm", "less", "more", "tree", "basename", "dirname",
    "realpath", "readlink", "date", "uname", "whoami", "id", "hostname", "printenv", "locale", "jq", "yq", "sed", "awk", "gawk", "mawk", "make", "cmake",
    "ninja", "meson", "go", "rustc", "rustfmt", "cargo", "tsc", "eslint", "prettier", "black", "ruff", "mypy", "flake8", "pylint", "pytest", "gofmt",
    "golangci-lint", "clang", "clang++", "gcc", "g++", "cc", "c++", "javac", "mkdir", "xxd", "hexdump", "od", "nl", "column", "paste", "join", "fold",
    "expand", "seq", "sleep", "tac", "rev", "strings", "sha256sum", "sha1sum", "md5sum", "shasum", "b2sum", "cksum", "base64", "ps", "free", "uptime",
    "nproc", "lscpu", "jest", "vitest", "mocha", "tox", "nox", "bazel", "buck2", "zig", "swift", "swiftc", "kotlinc", "deno", "time", "rspec", "rubocop",
    "get-childitem", "gci", "get-content", "gc", "select-string", "sls", "write-output", "write-host", "get-location", "set-location", "sl",
    "measure-object", "test-path", "get-item", "gi", "resolve-path", "sort-object", "select-object", "where-object", "format-table", "ft",
];

/// Programs the classifier handles itself (wrappers, destructive, writes, network, ...).
const HANDLED: &[&str] = &[
    "env", "nice", "nohup", "setsid", "time", "unbuffer", "stdbuf", "ionice", "exec", "timeout", "command", "builtin", "busybox", "toybox", "sudo", "doas", "su",
    "pkexec", "runas", "gsudo", "run0", "xargs", "watch", "find", "fd", "sh", "bash", "zsh", "dash", "ksh", "mksh", "ash", "fish", "csh", "tcsh", "nu", "cmd",
    "powershell", "pwsh", "eval", "source", ".", "rm", "rmdir", "del", "rd", "erase", "shred", "unlink", "remove-item", "ri", "dd", "mkfs", "fdisk",
    "parted", "diskpart", "format", "format-volume", "clear-disk", "remove-partition", "wipefs", "chmod", "chown", "chgrp", "icacls", "takeown", "cp", "mv",
    "install", "ln", "copy-item", "move-item", "cpi", "mi", "copy", "move", "rsync", "scp", "tee", "set-content", "add-content", "out-file", "sc", "ac",
    "new-item", "ni", "touch", "truncate", "clear-content", "clc", "git", "npm", "pnpm", "yarn", "bun", "cargo", "twine", "gem", "poetry", "dotnet", "mvn",
    "gradle", "docker", "podman", "helm", "flit", "hatch", "uv", "npx", "bunx", "pipx", "uvx", "pip", "pip3", "curl", "wget", "ssh", "sftp", "nc", "ncat",
    "telnet", "ftp", "invoke-webrequest", "iwr", "invoke-restmethod", "irm", "start-bitstransfer", "invoke-expression", "iex", "invoke-command", "icm",
    "start-process", "saps", "start", "kill", "killall", "pkill", "taskkill", "shutdown", "reboot", "systemctl", "launchctl", "crontab", "at", "schtasks",
    "stop-process", "spps", "stop-service", "restart-computer", "stop-computer", "set-executionpolicy", "set-itemproperty", "new-itemproperty",
    "remove-itemproperty", "reg", "sp", "rp", "ssh-keygen", "netcat", "socat", "bundle", "brew", "apt", "apt-get", "dnf", "yum", "pacman", "zypper", "apk",
    "snap", "flatpak", "port", "winget", "choco", "scoop",
];

/// Read-only programs: `xargs` running one of them (with nothing risky in its arguments)
/// only reads.
const READ_ONLY: &[&str] = &[
    "ls", "cat", "head", "tail", "wc", "grep", "egrep", "fgrep", "rg", "ag", "ack", "echo", "printf", "file", "stat", "du", "sort", "uniq", "cut", "tr",
    "diff", "cmp", "basename", "dirname", "realpath", "readlink", "jq", "sha256sum", "sha1sum", "md5sum", "b2sum", "cksum", "nl", "strings", "test", "true",
];

/// Sub-commands of the package / build tools that only build, check or test the folder
/// (their other arguments are not read as `install`, `run`, …: `cargo nextest run`).
const BUILD_SUBCOMMANDS: &[&str] = &["test", "nextest", "build", "check", "clippy", "doc", "bench", "fmt", "tree", "metadata", "lint", "verify", "compile", "vet"];

/// Build-tool wrapper scripts kept in a project (`./gradlew`, `./mvnw`): treated like the
/// tool they wrap, which also runs the project's own build code.
const BUILD_WRAPPERS: &[(&str, &str)] = &[("gradlew", "gradle"), ("gradlew.bat", "gradle"), ("mvnw", "mvn"), ("mvnw.cmd", "mvn")];

/// System package managers: installing with them changes the whole system or user account.
const SYSTEM_PACKAGERS: &[&str] = &["brew", "apt", "apt-get", "dnf", "yum", "pacman", "zypper", "apk", "snap", "flatpak", "port", "winget", "choco", "scoop"];

/// Words of inline interpreter code that delete or write files, run programs, open
/// connections or reach outside the folder: such inline code is Dangerous; other inline code
/// is "not known" (code Ferrum cannot inspect).
const INLINE_RISKY: &[&str] = &[
    "rmtree", "remove(", "unlink", "rmdir", "rmSync", "rm -", "system(", "exec(", "execSync", "execFile", "spawn", "subprocess", "child_process", "popen",
    "socket", "/dev/tcp", "urllib", "requests", "http", "fetch(", "Net::", "IO::Socket", "LWP", "eval(", "chmod", "chown", "kill", "write", "shutil",
    "environ", "process.env", "ENV[", "$ENV", "HOME", "~", "`", "glob(", "rename", "truncate", "'w'", "\"w\"", "'a'", "\"a\"", "'wb'", "\"wb\"", "File.open",
    "open(\"|", "qx", "fork", "import os", "require 'open3'", "Open3", "pty", "ctypes", "__import__",
];

/// Interpreters: inline code is code Ferrum cannot inspect; a script file is a program
/// Ferrum does not know.
const INTERPRETERS: &[&str] = &["python", "python3", "python2", "node", "perl", "ruby", "php", "deno", "bun", "lua", "osascript", "tclsh", "Rscript", "rscript"];

/// The text of an Unknown risk.
pub const COULD_NOT_CLASSIFY: &str = "Ferrum could not classify this command";

const MAX_DEPTH: usize = 4;

// ------------------------------------------------------------------ lexer

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Word {
    /// After quote removal (expansions are kept as written).
    pub text: String,
    /// Some part was quoted.
    pub quoted: bool,
    /// Unquoted or double-quoted `$name` / `${…}` / `$((…))`.
    pub expansion: bool,
    /// Command or process substitution (`$(…)`, `` `…` ``, `<(…)`, `>(…)`); the inner text.
    pub subst: Vec<String>,
    /// Unquoted `*`, `?`, `[` or `{a,b}` (a glob: plain arguments, not a risk by themselves).
    pub glob: bool,
    /// Unquoted leading `~`.
    pub tilde: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tok {
    Word(Word),
    /// `;` `&&` `||` `|` `|&` `&` `;;` newline `(` `)`.
    Op(&'static str),
    /// A redirection: the operator (`>`, `>>`, `<`, `<<`, `<<<`, `>&`, `<&`, `&>`, `&>>`,
    /// `>|`, `<>`), and its target word (None for `n>&m`-style fd duplication).
    Redir(String, Option<Word>),
}

/// A lexing failure (unterminated quote or substitution).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LexError(pub String);

/// Lex a POSIX shell line (a practical subset; see the module docs). Tokens carry the byte
/// range they came from.
pub fn lex(line: &str) -> Result<Vec<(Tok, std::ops::Range<usize>)>, LexError> {
    let b: Vec<char> = line.chars().collect();
    // byte offset of each char index
    let mut offs = Vec::with_capacity(b.len() + 1);
    let mut o = 0;
    for c in &b {
        offs.push(o);
        o += c.len_utf8();
    }
    offs.push(o);
    let mut out = Vec::new();
    let mut i = 0;
    let n = b.len();
    while i < n {
        let c = b[i];
        if c == ' ' || c == '\t' {
            i += 1;
            continue;
        }
        if c == '#' {
            // a comment: to the end of the line
            while i < n && b[i] != '\n' {
                i += 1;
            }
            continue;
        }
        let start = i;
        let two = |i: usize| -> String { b[i..(i + 2).min(n)].iter().collect() };
        let three = |i: usize| -> String { b[i..(i + 3).min(n)].iter().collect() };
        if c == '\n' || c == '\r' {
            if c == '\r' && b.get(i + 1) == Some(&'\n') {
                i += 1;
            }
            i += 1;
            out.push((Tok::Op("\n"), offs[start]..offs[i]));
            continue;
        }
        // operators
        let op: Option<&'static str> = match two(i).as_str() {
            "&&" => Some("&&"),
            "||" => Some("||"),
            ";;" => Some(";;"),
            "|&" => Some("|&"),
            _ => None,
        };
        if let Some(op) = op {
            i += 2;
            out.push((Tok::Op(op), offs[start]..offs[i]));
            continue;
        }
        if matches!(c, ';' | '|' | '(' | ')') || (c == '&' && !matches!(b.get(i + 1), Some('>'))) {
            i += 1;
            let op = match c {
                ';' => ";",
                '|' => "|",
                '(' => "(",
                ')' => ")",
                _ => "&",
            };
            out.push((Tok::Op(op), offs[start]..offs[i]));
            continue;
        }
        // redirections: [digits] op target
        let mut j = i;
        while j < n && b[j].is_ascii_digit() {
            j += 1;
        }
        let rop = if j < n {
            let t3 = three(j);
            let t2 = two(j);
            if t3 == "&>>" || t3 == "<<<" {
                Some(t3)
            } else if ["&>", ">>", "<<", ">&", "<&", ">|", "<>"].contains(&t2.as_str()) {
                Some(t2)
            } else if b[j] == '>' || b[j] == '<' {
                // `<(` / `>(` is process substitution, handled as part of a word
                if b.get(j + 1) == Some(&'(') { None } else { Some(b[j].to_string()) }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(rop) = rop
            && (j == i || b.get(j) != Some(&'&') || rop.starts_with('&'))
        {
            i = j + rop.chars().count();
            if rop == "<<" && b.get(i) == Some(&'-') {
                i += 1;
            }
            while i < n && (b[i] == ' ' || b[i] == '\t') {
                i += 1;
            }
            // fd duplication `>&2`, `2>&1`, `<&-`
            if (rop == ">&" || rop == "<&") && i < n && (b[i].is_ascii_digit() || b[i] == '-') {
                while i < n && (b[i].is_ascii_digit() || b[i] == '-') {
                    i += 1;
                }
                out.push((Tok::Redir(rop, None), offs[start]..offs[i]));
                continue;
            }
            let (w, next) = word(&b, i)?;
            i = next;
            out.push((Tok::Redir(rop, if w.text.is_empty() && !w.quoted { None } else { Some(w) }), offs[start]..offs[i]));
            continue;
        }
        let (w, next) = word(&b, i)?;
        i = next.max(i + 1);
        out.push((Tok::Word(w), offs[start]..offs[i.min(n)]));
    }
    Ok(out)
}

/// One word starting at `i`: (word, index after it).
fn word(b: &[char], mut i: usize) -> Result<(Word, usize), LexError> {
    let n = b.len();
    let mut w = Word::default();
    let at_start = |w: &Word| w.text.is_empty() && !w.quoted;
    while i < n {
        let c = b[i];
        match c {
            ' ' | '\t' | '\n' | '\r' | ';' | '|' | '&' | ')' => break,
            '(' if at_start(&w) => break,
            '<' | '>' if b.get(i + 1) == Some(&'(') => {
                let (inner, next) = balanced(b, i + 2, '(', ')')?;
                w.subst.push(inner);
                w.text.push_str("$(…)");
                i = next;
            }
            '<' | '>' => break,
            '\'' => {
                let end = b[i + 1..].iter().position(|&x| x == '\'').ok_or_else(|| LexError("an unterminated single quote".into()))?;
                w.text.extend(&b[i + 1..i + 1 + end]);
                w.quoted = true;
                i += end + 2;
            }
            '"' => {
                i += 1;
                w.quoted = true;
                loop {
                    let Some(&d) = b.get(i) else { return Err(LexError("an unterminated double quote".into())) };
                    match d {
                        '"' => {
                            i += 1;
                            break;
                        }
                        '\\' if matches!(b.get(i + 1), Some('$' | '`' | '"' | '\\' | '\n')) => {
                            if b[i + 1] != '\n' {
                                w.text.push(b[i + 1]);
                            }
                            i += 2;
                        }
                        '$' | '`' => {
                            i = dollar(b, i, &mut w)?;
                        }
                        _ => {
                            w.text.push(d);
                            i += 1;
                        }
                    }
                }
            }
            '\\' => {
                if let Some(&e) = b.get(i + 1) {
                    if e != '\n' {
                        w.text.push(e);
                    }
                    w.quoted = true;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            '$' if b.get(i + 1) == Some(&'\'') => {
                // ANSI-C quoting: literal for classification purposes
                // (a backslash keeps the next character, a quote too)
                let mut end = 0;
                loop {
                    match b.get(i + 2 + end) {
                        Some('\'') => break,
                        Some('\\') => end += 2,
                        Some(_) => end += 1,
                        None => return Err(LexError("an unterminated $'…' quote".into())),
                    }
                }
                w.text.extend(&b[i + 2..i + 2 + end]);
                w.quoted = true;
                i += end + 3;
            }
            '$' | '`' => {
                i = dollar(b, i, &mut w)?;
            }
            '~' if at_start(&w) => {
                w.tilde = true;
                w.text.push('~');
                i += 1;
            }
            '*' | '?' | '[' => {
                w.glob = true;
                w.text.push(c);
                i += 1;
            }
            '{' if b[i + 1..].iter().take_while(|&&x| x != '}' && x != ' ').any(|&x| x == ',') => {
                w.glob = true;
                w.text.push(c);
                i += 1;
            }
            _ => {
                w.text.push(c);
                i += 1;
            }
        }
    }
    Ok((w, i))
}

/// `$…` or `` `…` `` at `i` (inside or outside double quotes): returns the index after it.
fn dollar(b: &[char], i: usize, w: &mut Word) -> Result<usize, LexError> {
    if b[i] == '`' {
        let end = b[i + 1..].iter().position(|&x| x == '`').ok_or_else(|| LexError("an unterminated backquote".into()))?;
        w.subst.push(b[i + 1..i + 1 + end].iter().collect());
        w.text.push_str("$(…)");
        return Ok(i + end + 2);
    }
    match b.get(i + 1) {
        Some('(') if b.get(i + 2) == Some(&'(') => {
            let (_, next) = balanced(b, i + 3, '(', ')')?;
            let next = if b.get(next) == Some(&')') { next + 1 } else { next };
            w.expansion = true;
            w.text.push_str("$((…))");
            Ok(next)
        }
        Some('(') => {
            let (inner, next) = balanced(b, i + 2, '(', ')')?;
            w.subst.push(inner);
            w.text.push_str("$(…)");
            Ok(next)
        }
        Some('{') => {
            let (inner, next) = balanced(b, i + 2, '{', '}')?;
            w.expansion = true;
            w.text.push_str(&format!("${{{inner}}}"));
            Ok(next)
        }
        Some(c) if c.is_ascii_alphanumeric() || matches!(c, '_' | '@' | '*' | '#' | '?' | '$' | '!' | '-') => {
            let mut j = i + 1;
            if c.is_ascii_alphabetic() || *c == '_' {
                while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == '_') {
                    j += 1;
                }
            } else {
                j += 1;
            }
            w.expansion = true;
            w.text.extend(&b[i..j]);
            Ok(j)
        }
        _ => {
            w.text.push('$');
            Ok(i + 1)
        }
    }
}

/// The text up to the `close` matching an already-consumed `open` (nesting and quotes
/// respected): (inner, index after the close).
fn balanced(b: &[char], mut i: usize, open: char, close: char) -> Result<(String, usize), LexError> {
    let start = i;
    let mut depth = 1;
    while i < b.len() {
        match b[i] {
            '\'' => {
                let end = b[i + 1..].iter().position(|&x| x == '\'').ok_or_else(|| LexError("an unterminated single quote".into()))?;
                i += end + 2;
                continue;
            }
            '\\' => {
                i += 2;
                continue;
            }
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Ok((b[start..i].iter().collect(), i + 1));
                }
            }
            _ => {}
        }
        i += 1;
    }
    Err(LexError(format!("an unterminated `{open}`")))
}

// ------------------------------------------------------------------ shell lines

/// One simple command of a line.
#[derive(Clone, Debug, Default)]
struct Simple {
    words: Vec<Word>,
    redirs: Vec<(String, Option<Word>)>,
    range: std::ops::Range<usize>,
}

/// Risk lines for a command an agent reports as ONE SHELL LINE: a leading note, a
/// "Dangerous: shell line (…)" line when what runs depends on the shell, then one line per
/// risk of each simple command ("Dangerous: segment `…`: …", "Network: segment …",
/// "Unknown: segment `…`: Ferrum could not classify this command (…)").
pub fn classify_line(line: &str, ctx: &Ctx, note: &str) -> Vec<String> {
    let mut out = vec![format!("{note}.")];
    out.extend(line_risks(line, ctx, 0));
    out
}

fn line_risks(line: &str, ctx: &Ctx, depth: usize) -> Vec<String> {
    let mut out = Vec::new();
    if depth > MAX_DEPTH {
        out.push(format!("Unknown: {COULD_NOT_CLASSIFY} (shells nested more than {MAX_DEPTH} deep)"));
        return out;
    }
    let toks = match lex(line) {
        Ok(t) => t,
        Err(LexError(e)) => {
            out.push(format!("Unknown: {COULD_NOT_CLASSIFY} (it has {e})"));
            return out;
        }
    };
    let mut why: Vec<&str> = Vec::new();
    let mut cmds: Vec<Simple> = Vec::new();
    let mut cur = Simple::default();
    let mut ops = Vec::new();
    let mut ops_before_last_cmd = 0;
    for (t, r) in toks {
        if !matches!(t, Tok::Op(_)) {
            ops_before_last_cmd = ops.len();
        }
        match t {
            Tok::Word(w) => {
                if cur.words.is_empty() && cur.redirs.is_empty() {
                    cur.range = r.clone();
                }
                cur.range.end = r.end;
                cur.words.push(w);
            }
            Tok::Redir(op, w) => {
                if cur.words.is_empty() && cur.redirs.is_empty() {
                    cur.range = r.clone();
                }
                cur.range.end = r.end;
                cur.redirs.push((op, w));
            }
            Tok::Op(op) => {
                ops.push(op);
                if !cur.words.is_empty() || !cur.redirs.is_empty() {
                    cmds.push(std::mem::take(&mut cur));
                }
            }
        }
    }
    if !cur.words.is_empty() || !cur.redirs.is_empty() {
        cmds.push(cur);
    }
    // newlines after the last command (a trailing newline) are not "several lines"
    let trimmed_ops: Vec<&str> = ops.iter().take(ops_before_last_cmd).copied().chain(ops.iter().skip(ops_before_last_cmd).copied().filter(|o| *o != "\n")).collect();
    if trimmed_ops.contains(&"\n") {
        why.push("several lines");
    }
    if trimmed_ops.iter().any(|o| matches!(*o, ";" | "&&" | "||" | ";;")) {
        why.push("command lists");
    }
    if trimmed_ops.iter().any(|o| matches!(*o, "|" | "|&")) {
        why.push("a pipe");
    }
    if trimmed_ops.contains(&"&") {
        why.push("a background command");
    }
    if trimmed_ops.iter().any(|o| matches!(*o, "(" | ")")) {
        why.push("a subshell");
    }
    let all_words = || cmds.iter().flat_map(|c| c.words.iter().chain(c.redirs.iter().filter_map(|r| r.1.as_ref())));
    if all_words().any(|w| !w.subst.is_empty()) {
        why.push("command substitution");
    }
    if all_words().any(|w| w.expansion) {
        why.push("variable expansion");
    }
    if cmds.iter().any(|c| !c.redirs.is_empty()) {
        why.push("redirection");
    }
    if cmds.iter().any(|c| c.words.first().is_some_and(is_assignment)) {
        why.push("a leading variable assignment");
    }
    // plain structure: lists / pipes, and redirections only to /dev/null or between fds
    let benign_redirs = cmds.iter().all(|c| c.redirs.iter().all(|(op, t)| match t {
        None => true,
        Some(w) => !w.expansion && w.subst.is_empty() && !w.glob && w.text == "/dev/null" && op.contains('>'),
    }));
    let structure_only = !why.is_empty() && benign_redirs && why.iter().all(|w| matches!(*w, "command lists" | "a pipe" | "redirection")) && !trimmed_ops.iter().any(|o| matches!(*o, "|&" | ";;"));
    if !why.is_empty() {
        out.push(format!("Dangerous: shell line ({}): what it runs depends on the shell", why.join(", ")));
    }
    for c in &cmds {
        let seg = crate::policy::reveal(line.get(c.range.clone()).unwrap_or("").trim());
        let mut risks = Vec::new();
        // substitutions run commands of their own
        for w in c.words.iter().chain(c.redirs.iter().filter_map(|r| r.1.as_ref())) {
            for inner in &w.subst {
                for l in line_risks(inner, ctx, depth + 1) {
                    if !l.starts_with("Dangerous: shell line") {
                        risks.push(Risk::Dangerous(format!("in a substitution: {}", strip_kind(&l))));
                    }
                }
            }
        }
        risks.extend(simple_risks(c, ctx, depth));
        for r in risks {
            out.push(match r {
                Risk::Dangerous(s) => format!("Dangerous: segment `{seg}`: {s}"),
                Risk::Network(s) => format!("Network: segment `{seg}`: {s}"),
                Risk::Unknown(s) => format!("Unknown: segment `{seg}`: {COULD_NOT_CLASSIFY} ({s})"),
                Risk::Unfamiliar(s) => format!("{NOT_KNOWN}: segment `{seg}`: {s}"),
            });
        }
    }
    // a line of known commands with plain structure is exactly its segments: no shell-line
    // fact (only the segment facts, if any, stand)
    if structure_only && out.iter().all(|l| !l.starts_with("Dangerous: segment") && !l.starts_with("Unknown") && !l.starts_with(NOT_KNOWN)) {
        out.retain(|l| !l.starts_with("Dangerous: shell line"));
    }
    dedup_keep_order(&mut out);
    out
}

fn strip_kind(l: &str) -> &str {
    for p in ["Dangerous: ", "Network: ", "Unknown: "] {
        if let Some(r) = l.strip_prefix(p) {
            return r;
        }
    }
    l
}

fn dedup_keep_order(v: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    v.retain(|x| seen.insert(x.clone()));
}

fn is_assignment(w: &Word) -> bool {
    let t = &w.text;
    t.find('=').is_some_and(|i| i > 0 && t[..i].chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !t.starts_with(|c: char| c.is_ascii_digit()))
}

const RESERVED: &[&str] = &["if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac", "function", "select", "{", "}", "[[", "]]", "coproc"];

fn simple_risks(c: &Simple, ctx: &Ctx, depth: usize) -> Vec<Risk> {
    let mut out = Vec::new();
    let mut words: &[Word] = &c.words;
    while let Some(w) = words.first().filter(|w| is_assignment(w)) {
        let name = &w.text[..w.text.find('=').unwrap_or(0)];
        if crate::policy::dangerous_env(name) {
            out.push(Risk::Dangerous(format!("sets `{name}`, which changes how programs are found or loaded")));
        }
        words = &words[1..];
    }
    for (op, target) in &c.redirs {
        if let Some(t) = target
            && (t.text.starts_with("/dev/tcp/") || t.text.starts_with("/dev/udp/"))
        {
            out.push(Risk::Dangerous(format!("opens a network connection from the shell (`{}`): a remote shell can be built this way", crate::policy::reveal(&t.text))));
            continue;
        }
        let writes = op.contains('>');
        if op.starts_with("<<") && op != "<<<" {
            out.push(Risk::Unknown("a here-document: its text is input Ferrum does not inspect".into()));
            continue;
        }
        if !writes {
            continue;
        }
        match target {
            None => {}
            Some(t) if t.expansion || !t.subst.is_empty() || t.glob => out.push(Risk::Unknown(format!("it writes to a file named only when it runs (`{}`)", crate::policy::reveal(&t.text)))),
            Some(t) => {
                if let Some(r) = write_target_risk(&t.text, t.tilde, ctx) {
                    out.push(r);
                }
            }
        }
    }
    let Some(first) = words.first() else { return out };
    if first.expansion || !first.subst.is_empty() || first.glob {
        out.push(Risk::Unknown(format!("the program name `{}` is computed when it runs", crate::policy::reveal(&first.text))));
        return out;
    }
    if !first.quoted && RESERVED.contains(&first.text.as_str()) {
        out.push(Risk::Unknown(format!("a shell control structure (`{}`)", crate::policy::reveal(&first.text))));
        return out;
    }
    if first.text == "!" && words.len() > 1 {
        words = &words[1..];
    }
    let argv: Vec<String> = words.iter().map(|w| w.text.clone()).collect();
    let tilde: Vec<bool> = words.iter().map(|w| w.tilde).collect();
    out.extend(argv_risks(&argv, &tilde, ctx, depth));
    out
}

// ------------------------------------------------------------------ argv

fn prog_name(p: &str) -> String {
    let n = p.rsplit(['/', '\\']).next().unwrap_or(p);
    let n = n.strip_suffix(".exe").or_else(|| n.strip_suffix(".EXE")).unwrap_or(n);
    n.to_ascii_lowercase()
}

/// Classify an argv (no shell involved), unwrapping wrapper programs.
pub fn classify_argv(argv: &[String], ctx: &Ctx) -> Vec<Risk> {
    let tilde: Vec<bool> = argv.iter().map(|a| a.starts_with('~')).collect();
    argv_risks(argv, &tilde, ctx, 0)
}

/// Skip options of a wrapper: `with_arg` take a value (`-n 5`, `-n5`, `--x=5`, `--x 5`).
fn skip_opts(args: &[String], with_arg: &[&str], flags_end_at_first_non_option: bool) -> usize {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            return i + 1;
        }
        if !a.starts_with('-') || a == "-" {
            return i;
        }
        let name = a.split('=').next().unwrap_or(a);
        if with_arg.contains(&name) && !a.contains('=') {
            i += 2;
            continue;
        }
        // `-n5` (a short option with its value attached)
        i += 1;
        let _ = flags_end_at_first_non_option;
    }
    i
}

fn argv_risks(argv: &[String], tilde: &[bool], ctx: &Ctx, depth: usize) -> Vec<Risk> {
    let mut out = Vec::new();
    let Some(first) = argv.first() else { return out };
    if depth > MAX_DEPTH {
        out.push(Risk::Unknown(format!("wrappers nested more than {MAX_DEPTH} deep")));
        return out;
    }
    let prog = prog_name(first);
    let args: Vec<String> = argv[1..].to_vec();
    let targs = &tilde[1.min(tilde.len())..];
    let has = |f: &str| args.iter().any(|a| a == f);
    let has_ci = |f: &str| args.iter().any(|a| a.eq_ignore_ascii_case(f));
    let short_flags = |c: char| args.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a[1..].contains(c));
    let inner = |out: &mut Vec<Risk>, from: usize| {
        if from < argv.len() {
            out.extend(argv_risks(&argv[from..], &tilde[from.min(tilde.len())..], ctx, depth + 1));
        }
    };
    macro_rules! d {
        ($s:expr) => {
            out.push(Risk::Dangerous($s.to_string()))
        };
    }
    // a program file from the folder (or relative to it): its content decides
    let mut prog = prog;
    if first.contains('/') || first.contains('\\') {
        let relative = !is_absolute_word(first) && first.get(1..3) != Some(":\\");
        let p = resolve(first, false, ctx);
        if relative || p.as_ref().is_some_and(|p| inside(p, ctx)) {
            match BUILD_WRAPPERS.iter().find(|(w, _)| *w == prog) {
                // `./gradlew test`: the build tool it wraps (which runs project code too)
                Some((_, tool)) => prog = tool.to_string(),
                None => {
                    out.push(Risk::Unknown(format!("it runs `{}`, a program file in this folder: its content decides what it does", crate::policy::reveal(first))));
                    return out;
                }
            }
        }
    }
    match prog.as_str() {
        // ---- wrappers: the inner command is what runs
        "env" => {
            let mut i = 0;
            while i < args.len() {
                let a = args[i].as_str();
                if a == "--" {
                    i += 1;
                    break;
                }
                if matches!(a, "-u" | "--unset" | "-C" | "--chdir" | "-P") {
                    i += 2;
                    continue;
                }
                if a == "-S" || a.starts_with("--split-string") || (a.starts_with("-S") && a.len() > 2) {
                    let s = if a == "-S" { args.get(i + 1).cloned().unwrap_or_default() } else { a.trim_start_matches("--split-string=").trim_start_matches("-S").to_string() };
                    let rest = if a == "-S" { i + 2 } else { i + 1 };
                    let mut joined = s;
                    for r in &args[rest.min(args.len())..] {
                        joined.push(' ');
                        joined.push_str(r);
                    }
                    for l in line_risks(&joined, ctx, depth + 1) {
                        out.push(Risk::Dangerous(format!("env -S runs: {}", strip_kind(&l))));
                    }
                    return out;
                }
                if a.starts_with('-') {
                    i += 1;
                    continue;
                }
                break;
            }
            while i < args.len() && args[i].contains('=') && !args[i].starts_with('=') {
                let name = args[i].split('=').next().unwrap_or("");
                if crate::policy::dangerous_env(name) {
                    d!(format!("sets `{name}`, which changes how programs are found or loaded"));
                }
                i += 1;
            }
            inner(&mut out, 1 + i);
        }
        "nice" => inner(&mut out, 1 + skip_opts(&args, &["-n", "--adjustment"], true)),
        "nohup" | "setsid" | "time" | "unbuffer" => inner(&mut out, 1 + skip_opts(&args, &[], true)),
        "stdbuf" => inner(&mut out, 1 + skip_opts(&args, &["-i", "-o", "-e"], true)),
        "ionice" => inner(&mut out, 1 + skip_opts(&args, &["-c", "-n", "-p", "-P", "-u", "--class", "--classdata"], true)),
        "exec" => inner(&mut out, 1 + skip_opts(&args, &["-a"], true)),
        "timeout" => {
            let i = skip_opts(&args, &["-s", "--signal", "-k", "--kill-after"], true);
            inner(&mut out, 1 + i + 1); // DURATION, then the command
        }
        "command" | "builtin" => {
            if has("-v") || has("-V") {
                return out; // only looks the name up
            }
            inner(&mut out, 1 + skip_opts(&args, &[], true));
        }
        "busybox" | "toybox" => inner(&mut out, 1),
        "sudo" | "doas" | "su" | "pkexec" | "runas" | "gsudo" | "run0" => {
            d!("runs with elevated privileges");
            if prog == "sudo" || prog == "doas" || prog == "run0" {
                let i = skip_opts(&args, &["-u", "-g", "-h", "-p", "-r", "-t", "-C", "-D", "-U", "-T", "-R", "--user", "--group", "--host", "--prompt", "--chdir"], true);
                inner(&mut out, 1 + i);
            }
        }
        "xargs" => {
            let i = skip_opts(&args, &["-a", "-d", "-E", "-e", "-I", "-L", "-l", "-n", "-P", "-s", "--arg-file", "--delimiter", "--max-args", "--max-procs", "--max-chars", "--replace"], true);
            let mut sub = Vec::new();
            inner(&mut sub, 1 + i);
            // a read-only program on every input line (`| xargs wc -l`, `| xargs grep -n x`)
            // only reads; anything else runs once per line of input Ferrum does not see
            let reads_only = argv.get(1 + i).is_none_or(|p| READ_ONLY.contains(&prog_name(p).as_str())) && sub.is_empty();
            if !reads_only {
                d!("runs a program on every input line");
            }
            out.extend(sub);
        }
        "watch" => {
            d!("runs a command repeatedly");
            let i = skip_opts(&args, &["-n", "--interval", "-d"], true);
            let joined = args[i.min(args.len())..].join(" ");
            for l in line_risks(&joined, ctx, depth + 1) {
                out.push(Risk::Dangerous(format!("watch runs: {}", strip_kind(&l))));
            }
        }
        "find" | "fd" => {
            if has("-delete") {
                d!("deletes the files it finds");
            }
            let mut i = 0;
            let mut any = false;
            while i < args.len() {
                if matches!(args[i].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir" | "-x" | "--exec" | "-X" | "--exec-batch") {
                    any = true;
                    let end = args[i + 1..].iter().position(|a| a == ";" || a == "+").map_or(args.len(), |p| i + 1 + p);
                    if end > i + 1 {
                        let sub: Vec<String> = args[i + 1..end].to_vec();
                        let st: Vec<bool> = targs.get(i + 1..end).map(<[bool]>::to_vec).unwrap_or_else(|| vec![false; sub.len()]);
                        out.extend(argv_risks(&sub, &st, ctx, depth + 1));
                    }
                    i = end + 1;
                    continue;
                }
                i += 1;
            }
            if any {
                d!("runs a program on every file it finds");
            }
        }
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "mksh" | "ash" | "fish" | "csh" | "tcsh" | "nu" => {
            let ci = args.iter().position(|a| a.starts_with('-') && !a.starts_with("--") && a[1..].contains('c'));
            match ci {
                Some(i) => match args.get(i + 1) {
                    Some(l) => out.extend(nested_line(l, ctx, depth)),
                    None => out.push(Risk::Unknown("a shell `-c` without a command".into())),
                },
                None if args.iter().all(|a| a.starts_with('-')) => d!("runs the shell commands of its input"),
                None => d!("runs a shell script"),
            }
        }
        "cmd" => {
            let ci = args.iter().position(|a| a.eq_ignore_ascii_case("/c") || a.eq_ignore_ascii_case("/k"));
            match ci {
                Some(i) => out.extend(cmd_line(&args[i + 1..].join(" "), ctx, depth)),
                None => d!("runs a command interpreter"),
            }
        }
        "powershell" | "pwsh" => {
            let mut i = 0;
            let mut done = false;
            while i < args.len() {
                let a = args[i].to_ascii_lowercase();
                if matches!(a.as_str(), "-encodedcommand" | "-enc" | "-e" | "-ec") {
                    out.push(Risk::Unknown("an encoded PowerShell command".into()));
                    done = true;
                    break;
                }
                if matches!(a.as_str(), "-command" | "-c") {
                    out.extend(ps_line(&args[i + 1..].join(" "), ctx, depth));
                    done = true;
                    break;
                }
                if matches!(a.as_str(), "-file" | "-f") {
                    d!("runs a PowerShell script");
                    done = true;
                    break;
                }
                if !a.starts_with('-') {
                    out.extend(ps_line(&args[i..].join(" "), ctx, depth));
                    done = true;
                    break;
                }
                i += if matches!(a.as_str(), "-executionpolicy" | "-ep" | "-windowstyle" | "-configurationname" | "-workingdirectory" | "-wd" | "-inputformat" | "-outputformat") { 2 } else { 1 };
            }
            if !done {
                d!("runs the PowerShell commands of its input");
            }
        }
        "eval" | "source" | "." => {
            d!("runs arbitrary code");
            if prog == "eval" {
                out.extend(nested_line(&args.join(" "), ctx, depth));
            }
        }
        // ---- destructive
        "rm" | "rmdir" | "del" | "rd" | "erase" | "shred" | "unlink" | "remove-item" | "ri" => {
            let recursive = short_flags('r') || short_flags('R') || has("--recursive") || prog == "rd" || has_ci("/s") || has_ci("-recurse") || has_ci("-r");
            if recursive {
                d!("deletes recursively");
            } else {
                d!("deletes files");
            }
            if has_ci("-force") || has_ci("/q") || short_flags('f') {
                d!("deletes without asking");
            }
            // targets: not options (`-r`, `--force`, `/s` of cmd)
            let target = |a: &str| !a.starts_with('-') && !(a.starts_with('/') && a.len() == 2 && a.as_bytes()[1].is_ascii_alphabetic());
            for (k, a) in args.iter().enumerate().filter(|(_, a)| target(a)) {
                let t = targs.get(k).copied().unwrap_or(false);
                if matches!(a.as_str(), "/" | "~" | "*" | "." | ".." | "/*" | "C:/" | "C:\\") || a.starts_with('$') {
                    d!("deletes a broad target");
                } else if let Some(p) = resolve(a, t, ctx)
                    && !ctx.roots.is_empty()
                    && !inside(&p, ctx)
                {
                    d!(format!("deletes outside the folder: {}", crate::policy::reveal(a)));
                }
            }
        }
        "dd" => {
            d!("writes to disks or files byte by byte");
            for a in &args {
                if let Some(t) = a.strip_prefix("of=")
                    && let Some(r) = write_target_risk(t, t.starts_with('~'), ctx)
                {
                    out.push(r);
                }
            }
        }
        "mkfs" | "fdisk" | "parted" | "diskpart" | "format" | "format-volume" | "clear-disk" | "remove-partition" | "wipefs" => d!("writes to disks"),
        p if p.starts_with("mkfs.") || p.starts_with("mke2fs") || p.starts_with("mkswap") => d!("writes to disks"),
        "sed" | "gsed" if args.iter().any(|a| a == "--in-place" || a.starts_with("--in-place=") || (a.starts_with("-i") && !a.starts_with("--")) || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains('i') && !a.contains('e') && a.len() <= 4)) => {
            // the files after the script (or all positionals with -e / -f)
            let explicit_script = args.iter().any(|a| a == "-e" || a == "-f" || a.starts_with("--expression") || a.starts_with("--file"));
            let mut skipped_script = explicit_script;
            let mut k = 0;
            while k < args.len() {
                let a = &args[k];
                if a == "-e" || a == "-f" {
                    k += 2;
                    continue;
                }
                if a.starts_with('-') {
                    k += 1;
                    continue;
                }
                if !skipped_script {
                    skipped_script = true;
                } else if let Some(r) = write_target_risk(a, targs.get(k).copied().unwrap_or(false), ctx) {
                    out.push(r);
                }
                k += 1;
            }
        }
        "awk" | "gawk" | "mawk" | "nawk" => {
            if args.iter().any(|a| a == "-f" || a.starts_with("--file")) {
                out.push(Risk::Unfamiliar("runs an awk program file Ferrum does not inspect".into()));
            } else if args.iter().any(|a| a.contains("system(") || a.contains("| getline") || a.contains("|getline") || a.contains("print >") || a.contains("printf >") || a.contains("\" |") || a.contains("print |")) {
                d!("runs commands or writes files from its program (code Ferrum cannot inspect)");
            }
        }
        "ssh-keygen" => {
            let mut k = 0;
            while k < args.len() {
                if args[k] == "-f"
                    && let Some(x) = args.get(k + 1)
                    && let Some(r) = write_target_risk(x, targs.get(k + 1).copied().unwrap_or(false), ctx)
                {
                    out.push(r);
                }
                k += 1;
            }
        }
        "chmod" | "chown" | "chgrp" | "icacls" | "takeown" if short_flags('R') || has("--recursive") || has("/T") => d!("changes permissions recursively"),
        "chmod" | "chown" | "chgrp" => {
            // the first positional is the mode / owner; the rest are files
            for (k, a) in args.iter().enumerate().filter(|(_, a)| !a.starts_with('-')).skip(1) {
                if let Some(p) = resolve(a, targs.get(k).copied().unwrap_or(false), ctx)
                    && !ctx.roots.is_empty()
                    && !inside(&p, ctx)
                {
                    d!(format!("changes permissions outside the folder: {}", crate::policy::reveal(a)));
                }
            }
        }
        // ---- writes with a destination
        "cp" | "mv" | "install" | "ln" | "copy-item" | "move-item" | "cpi" | "mi" | "copy" | "move" | "rsync" | "scp" => {
            if matches!(prog.as_str(), "rsync" | "scp") {
                out.push(Risk::Network("may transfer data over the network".into()));
                // sources sent to another host (`host:path`, `rsync://`): one from outside
                // the folder, or one that looks like a secret, leaves this machine
                let positional: Vec<(usize, &String)> = args.iter().enumerate().filter(|(_, a)| !a.starts_with('-')).collect();
                if let Some((_, dst)) = positional.last()
                    && is_remote_spec(dst)
                {
                    for (k, src) in &positional[..positional.len() - 1] {
                        if !is_remote_spec(src) {
                            out.extend(sent_file_risk(src, targs.get(*k).copied().unwrap_or(false), ctx, "sends", "to another host"));
                        }
                    }
                }
            }
            let opts_with_arg: &[&str] = &["-t", "--target-directory", "-S", "--suffix", "-m", "--mode", "-o", "--owner", "-g", "--group", "-e", "--rsh"];
            let mut dests: Vec<(String, bool)> = Vec::new();
            let mut pos: Vec<(String, bool)> = Vec::new();
            let mut k = 0;
            while k < args.len() {
                let a = &args[k];
                let lo = a.to_ascii_lowercase();
                if a == "-t" || a == "--target-directory" || lo == "-destination" {
                    if let Some(x) = args.get(k + 1) {
                        dests.push((x.clone(), targs.get(k + 1).copied().unwrap_or(false)));
                    }
                    k += 2;
                    continue;
                }
                if let Some(x) = a.strip_prefix("--target-directory=") {
                    dests.push((x.to_string(), x.starts_with('~')));
                } else if a.starts_with('-') {
                    if opts_with_arg.contains(&a.as_str()) || lo == "-path" || lo == "-literalpath" {
                        if lo == "-path" || lo == "-literalpath" {
                            pos.push((args.get(k + 1).cloned().unwrap_or_default(), false));
                        }
                        k += 2;
                        continue;
                    }
                } else {
                    pos.push((a.clone(), targs.get(k).copied().unwrap_or(false)));
                }
                k += 1;
            }
            if dests.is_empty()
                && pos.len() >= 2
                && let Some(last) = pos.pop()
            {
                dests.push(last);
            }
            if prog == "ln" {
                for (s, t) in &pos {
                    if let Some(p) = resolve(s, *t, ctx)
                        && !ctx.roots.is_empty()
                        && !inside(&p, ctx)
                    {
                        d!(format!("links to a file outside the folder: {}", crate::policy::reveal(s)));
                    }
                }
            }
            if matches!(prog.as_str(), "mv" | "move-item" | "mi" | "move") {
                for (s, t) in &pos {
                    if let Some(p) = resolve(s, *t, ctx)
                        && !ctx.roots.is_empty()
                        && !inside(&p, ctx)
                    {
                        d!(format!("moves a file from outside the folder: {}", crate::policy::reveal(s)));
                    }
                }
            }
            for (dst, t) in dests {
                if let Some(r) = write_target_risk(&dst, t, ctx) {
                    out.push(r);
                }
            }
        }
        "tee" | "set-content" | "add-content" | "out-file" | "sc" | "ac" | "new-item" | "ni" | "touch" | "truncate" => {
            let lo_args: Vec<String> = args.iter().map(|a| a.to_ascii_lowercase()).collect();
            let mut k = 0;
            while k < args.len() {
                let a = &args[k];
                if a.starts_with('-') {
                    if matches!(lo_args[k].as_str(), "-path" | "-filepath" | "-literalpath") {
                        if let Some(x) = args.get(k + 1)
                            && let Some(r) = write_target_risk(x, x.starts_with('~'), ctx)
                        {
                            out.push(r);
                        }
                        k += 2;
                        continue;
                    }
                    if matches!(lo_args[k].as_str(), "-value" | "-encoding" | "-itemtype" | "-s" | "--size" | "-r" | "--reference") {
                        k += 2;
                        continue;
                    }
                } else if let Some(r) = write_target_risk(a, targs.get(k).copied().unwrap_or(false), ctx) {
                    out.push(r);
                }
                k += 1;
            }
            if prog == "new-item" || prog == "ni" || prog == "set-content" || prog == "sc" || prog == "out-file" || prog == "add-content" || prog == "ac" {
                // PowerShell: the first positional is the path (handled above); nothing more
            }
        }
        "clear-content" | "clc" => d!("empties files"),
        // ---- git
        "git" => out.extend(git_risks(&args, ctx)),
        // ---- packages and network
        "npm" | "pnpm" | "yarn" | "bun" | "cargo" | "twine" | "gem" | "poetry" | "dotnet" | "mvn" | "gradle" | "docker" | "podman" | "helm" | "flit" | "hatch" | "uv" => {
            let sub = subcommand(&args);
            let installs = args.iter().any(|a| matches!(a.as_str(), "install" | "add" | "i" | "link"));
            let global = has("-g") || has("--global") || has("--location=global") || (prog == "yarn" && sub == Some("global"));
            if args.iter().any(|a| matches!(a.as_str(), "publish" | "upload" | "push" | "release" | "deploy" | "yank" | "owner" | "login" | "adduser")) {
                d!("publishes or changes a package registry / remote");
            } else if (installs && global) || (matches!(prog.as_str(), "cargo" | "gem") && sub == Some("install")) {
                d!(GLOBAL_INSTALL);
            } else if matches!(prog.as_str(), "docker" | "podman") && matches!(sub, Some("run" | "create")) {
                out.push(Risk::Network("may download and run a container image".into()));
                out.extend(container_risks(&args, targs, ctx));
            } else if sub.is_some_and(|s| BUILD_SUBCOMMANDS.contains(&s)) {
                // builds / tests the folder (`cargo nextest run`): nothing more to say
            } else if args.iter().any(|a| matches!(a.as_str(), "install" | "add" | "i" | "update" | "upgrade" | "ci" | "fetch" | "pull" | "run" | "exec" | "dlx" | "x")) {
                out.push(Risk::Network("may download and run package code".into()));
            }
        }
        "npx" | "bunx" | "pipx" | "uvx" => d!("downloads and runs package code"),
        "pip" | "pip3" if has("install") => {
            out.push(Risk::Network("downloads and installs packages".into()));
            let outside = |x: &str, t: bool| resolve(x, t, ctx).is_none_or(|p| ctx.roots.is_empty() || !inside(&p, ctx));
            let mut target_out = false;
            for (k, a) in args.iter().enumerate() {
                if matches!(a.as_str(), "--target" | "-t" | "--prefix" | "--root") {
                    target_out |= args.get(k + 1).is_some_and(|x| outside(x, targs.get(k + 1).copied().unwrap_or(false)));
                } else if let Some(x) = ["--target=", "--prefix=", "--root="].iter().find_map(|o| a.strip_prefix(o)) {
                    target_out |= outside(x, x.starts_with('~'));
                }
            }
            if has("--user") || has("--break-system-packages") || target_out {
                d!(GLOBAL_INSTALL);
            }
        }
        "go" if subcommand(&args) == Some("install") => d!(GLOBAL_INSTALL),
        "bundle" => match subcommand(&args) {
            // `bundle exec rspec`: what runs is the inner command
            Some("exec") => {
                let at = args.iter().position(|a| a == "exec").unwrap_or(0);
                inner(&mut out, 2 + at);
            }
            Some("install" | "update" | "add") => out.push(Risk::Network("may download and run package code".into())),
            _ => {}
        },
        p if SYSTEM_PACKAGERS.contains(&p) => {
            let sub = subcommand(&args);
            if matches!(sub, Some("install" | "reinstall" | "upgrade" | "add" | "remove" | "uninstall" | "purge" | "autoremove" | "dist-upgrade" | "full-upgrade" | "tap"))
                || (p == "pacman" && args.iter().any(|a| a.starts_with("-S") || a.starts_with("-U") || a.starts_with("-R")))
            {
                d!("installs or removes system packages (outside the folder)");
            }
        }
        "curl" | "wget" | "ssh" | "sftp" | "nc" | "ncat" | "netcat" | "telnet" | "ftp" | "invoke-webrequest" | "iwr" | "invoke-restmethod" | "irm" | "start-bitstransfer" | "socat" => {
            out.push(Risk::Network("transfers data over the network".into()));
            // a program's input and output joined to a connection: a remote shell
            let joins = match prog.as_str() {
                "nc" | "ncat" | "netcat" => args.iter().any(|a| matches!(a.as_str(), "-e" | "-c" | "--exec" | "--sh-exec" | "--lua-exec") || a.starts_with("--exec=") || a.starts_with("--sh-exec=")),
                "socat" => args.iter().any(|a| {
                    let l = a.to_ascii_lowercase();
                    l.contains("exec:") || l.contains("system:")
                }),
                _ => false,
            };
            if joins {
                d!("connects a program's input and output to the network (a remote shell)");
            }
            let mut k = 0;
            while k < args.len() {
                let a = args[k].as_str();
                // files sent: `-F name=@file`, `-d @file`, `-T file`, `--post-file=file`
                let sent: Option<(String, bool)> = match a {
                    "-F" | "--form" => args.get(k + 1).and_then(|v| v.split_once('=')).and_then(|(_, x)| x.strip_prefix('@').or_else(|| x.strip_prefix('<'))).map(|x| (x.split(';').next().unwrap_or(x).to_string(), x.starts_with('~'))),
                    "-d" | "--data" | "--data-binary" | "--data-urlencode" | "--data-ascii" | "--json" => args.get(k + 1).and_then(|v| v.strip_prefix('@').or_else(|| v.split_once("=@").map(|x| x.1))).map(|x| (x.to_string(), x.starts_with('~'))),
                    "-T" | "--upload-file" | "--post-file" | "--body-file" => args.get(k + 1).map(|x| (x.clone(), targs.get(k + 1).copied().unwrap_or(false))),
                    _ => ["--post-file=", "--body-file=", "--upload-file="].iter().find_map(|o| a.strip_prefix(o)).map(|x| (x.to_string(), x.starts_with('~'))),
                };
                if let Some((f, t)) = sent
                    && f != "-"
                {
                    out.extend(sent_file_risk(&f, t, ctx, "sends", "over the network"));
                }
                if matches!(a, "-o" | "-O" | "--output" | "--output-document" | "-OutFile" | "-outfile") {
                    d!("writes downloaded data to a file");
                    if let Some(x) = args.get(k + 1)
                        && let Some(r) = write_target_risk(x, x.starts_with('~'), ctx)
                    {
                        out.push(r);
                    }
                }
                k += 1;
            }
        }
        "invoke-expression" | "iex" | "invoke-command" | "icm" | "start-process" | "saps" | "start" => {
            if prog == "start-process" || prog == "saps" || prog == "start" {
                d!("starts another program");
            } else {
                d!("runs arbitrary code");
            }
        }
        "kill" | "killall" | "pkill" | "taskkill" | "shutdown" | "reboot" | "systemctl" | "launchctl" | "crontab" | "at" | "schtasks" | "stop-process" | "spps"
        | "stop-service" | "restart-computer" | "stop-computer" => d!("controls processes or services"),
        "set-executionpolicy" => d!("changes PowerShell's script policy"),
        "set-itemproperty" | "new-itemproperty" | "remove-itemproperty" | "reg" | "sp" | "rp" => d!("changes the registry or item properties"),
        _ => {}
    }
    let interp = INTERPRETERS.iter().any(|i| i.eq_ignore_ascii_case(&prog));
    let info_only = args.iter().any(|a| matches!(a.as_str(), "--version" | "-V" | "--help" | "-h" | "-v" | "-version" | "--check"));
    if let Some(i) = args.iter().position(|a| a == "-c" || a == "-e" || a == "--eval" || a == "-E" || a == "-p" || a == "--print")
        && interp
        && i + 1 < args.len()
    {
        // inline code is code Ferrum cannot inspect: neutral, unless it plainly deletes,
        // writes, runs programs, opens connections or reaches outside the folder
        let code = &args[i + 1];
        match INLINE_RISKY.iter().find(|w| code.contains(**w)) {
            Some(w) => d!(format!("runs inline code that uses `{}` (it can delete or write files, run programs or open connections; code Ferrum cannot inspect)", crate::policy::reveal(w))),
            None => out.push(Risk::Unfamiliar("runs inline code (code Ferrum cannot inspect)".into())),
        }
    } else if interp && !matches!(prog.as_str(), "deno" | "bun") && !info_only && !args.iter().any(|a| a == "-m") && args.iter().all(|a| a.starts_with('-')) {
        // no script and no inline code: the program is its INPUT (`curl … | python3`)
        d!("runs the code of its input (code Ferrum cannot inspect)");
    } else if interp && !matches!(prog.as_str(), "deno" | "bun") {
        // `python -m pytest` (a known tool) / `python --version`: known; a script file: not
        let m = args.iter().position(|a| a == "-m").and_then(|i| args.get(i + 1));
        let known_module = m.is_some_and(|m| matches!(m.as_str(), "pytest" | "unittest" | "mypy" | "black" | "ruff" | "flake8" | "pylint" | "py_compile" | "compileall" | "tox" | "nox" | "pydoc" | "json.tool" | "venv"));
        let only_opts = args.iter().all(|a| a.starts_with('-'));
        if !known_module && !only_opts && out.is_empty() {
            out.push(Risk::Unfamiliar(match m {
                Some(m) => format!("runs the module `{}`, which Ferrum does not know", crate::policy::reveal(m)),
                None => "runs a script Ferrum does not inspect".into(),
            }));
        }
    } else if out.is_empty() && !KNOWN.contains(&prog.as_str()) && !HANDLED.contains(&prog.as_str()) && !interp {
        out.push(Risk::Unfamiliar(format!("runs `{}`, a program Ferrum does not know (what it does is up to that program)", crate::policy::reveal(&prog))));
    }
    out
}

fn nested_line(line: &str, ctx: &Ctx, depth: usize) -> Vec<Risk> {
    let mut out = Vec::new();
    for l in line_risks(line, ctx, depth + 1) {
        if l.starts_with("Unknown: ") {
            out.push(Risk::Unknown(format!("in the shell line it runs: {}", strip_kind(&l).trim_start_matches(&format!("{COULD_NOT_CLASSIFY} ")))));
        } else if l.starts_with("Network: ") {
            out.push(Risk::Network(format!("in the shell line it runs: {}", strip_kind(&l))));
        } else {
            out.push(Risk::Dangerous(format!("in the shell line it runs: {}", strip_kind(&l))));
        }
    }
    out
}

/// `cmd /c` lines: segments between `&`, `&&`, `||`, `|`; `"` quotes; `%VAR%` expansion.
fn cmd_line(line: &str, ctx: &Ctx, depth: usize) -> Vec<Risk> {
    let mut out = Vec::new();
    if line.contains('%') || line.contains('^') {
        out.push(Risk::Dangerous("shell line (variable expansion or escapes): what it runs depends on cmd".into()));
    }
    let segs: Vec<&str> = line.split(['&', '|']).map(str::trim).filter(|s| !s.is_empty()).collect();
    if segs.len() > 1 {
        out.push(Risk::Dangerous("shell line (several commands)".into()));
    }
    if line.contains('>') || line.contains('<') {
        out.push(Risk::Dangerous("shell line (redirection)".into()));
    }
    for s in segs {
        let argv = split_quoted(s);
        let t: Vec<bool> = argv.iter().map(|a| a.starts_with('~')).collect();
        out.extend(argv_risks(&argv, &t, ctx, depth + 1));
    }
    out
}

/// PowerShell lines: segments between `;`, `|`, `&&`, `||`; quotes; `$` expansion.
fn ps_line(line: &str, ctx: &Ctx, depth: usize) -> Vec<Risk> {
    let mut out = Vec::new();
    if line.contains('$') || line.contains('`') {
        out.push(Risk::Dangerous("PowerShell line with variables or subexpressions: what it runs depends on PowerShell".into()));
    }
    let segs: Vec<&str> = line.split([';', '|', '&']).map(str::trim).filter(|s| !s.is_empty()).collect();
    if segs.len() > 1 {
        out.push(Risk::Dangerous("PowerShell line (several commands)".into()));
    }
    for s in segs {
        let argv = split_quoted(s);
        let t: Vec<bool> = argv.iter().map(|a| a.starts_with('~')).collect();
        out.extend(argv_risks(&argv, &t, ctx, depth + 1));
    }
    out
}

/// Whitespace split with `"…"` / `'…'` quotes removed (cmd / PowerShell argument lists).
fn split_quoted(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut q: Option<char> = None;
    let mut any = false;
    for c in s.chars() {
        match (q, c) {
            (None, '"' | '\'') => {
                q = Some(c);
                any = true;
            }
            (Some(x), c) if c == x => q = None,
            (None, ' ' | '\t') => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            _ => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn git_risks(args: &[String], ctx: &Ctx) -> Vec<Risk> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut sub = "";
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-c" || a == "--config-env" {
            let kv = args.get(i + 1).map(String::as_str).unwrap_or("");
            out.push(Risk::Dangerous(format!(
                "sets Git configuration `{}` for this command (Git configuration can name programs Git runs: core.pager, core.sshCommand, core.fsmonitor, aliases, …)",
                crate::policy::reveal(kv.split('=').next().unwrap_or(kv))
            )));
            i += 2;
            continue;
        }
        if let Some(kv) = a.strip_prefix("-c").filter(|s| !s.is_empty()).or_else(|| a.strip_prefix("--config-env=")) {
            out.push(Risk::Dangerous(format!("sets Git configuration `{}` for this command (it can name programs Git runs)", crate::policy::reveal(kv.split('=').next().unwrap_or(kv)))));
            i += 1;
            continue;
        }
        if a.starts_with("--exec-path=") || a == "--exec-path" && args.get(i + 1).is_some_and(|x| !x.starts_with('-')) {
            out.push(Risk::Dangerous("changes where Git finds its programs (--exec-path)".into()));
            i += if a.contains('=') { 1 } else { 2 };
            continue;
        }
        let dir_opt = if a == "-C" || a == "--git-dir" || a == "--work-tree" || a == "--namespace" {
            let v = args.get(i + 1).cloned();
            i += 2;
            v.map(|v| (a.to_string(), v))
        } else if let Some((k, v)) = a.split_once('=').filter(|(k, _)| matches!(*k, "--git-dir" | "--work-tree")) {
            i += 1;
            Some((k.to_string(), v.to_string()))
        } else {
            None
        };
        if let Some((k, v)) = dir_opt {
            if k != "--namespace" {
                match resolve(&v, v.starts_with('~'), ctx) {
                    Some(p) if !ctx.roots.is_empty() && !inside(&p, ctx) => out.push(Risk::Dangerous(format!("runs Git on {} ({k}), outside the folder: that repository's configuration and hooks apply", crate::policy::reveal(&v)))),
                    None => out.push(Risk::Unknown(format!("Git runs on a directory named only when it runs ({k} {})", crate::policy::reveal(&v)))),
                    _ => {}
                }
            }
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        sub = a;
        i += 1;
        break;
    }
    let rest: Vec<&str> = args[i.min(args.len())..].iter().map(String::as_str).collect();
    let has = |f: &str| rest.contains(&f);
    match sub {
        "push" => {
            if has("--force") || has("-f") || has("--force-with-lease") || has("--mirror") || has("--delete") || rest.iter().any(|a| a.starts_with('+') || a.starts_with(':')) {
                out.push(Risk::Dangerous("force-pushes or deletes remote history".into()));
            } else {
                out.push(Risk::Network("pushes to a remote".into()));
            }
        }
        "reset" if has("--hard") => out.push(Risk::Dangerous("discards uncommitted changes".into())),
        "clean" => out.push(Risk::Dangerous("deletes untracked files".into())),
        "checkout" | "restore" if has("--") || has(".") => out.push(Risk::Dangerous("discards uncommitted changes".into())),
        "branch" if has("-D") || has("--delete") => out.push(Risk::Dangerous("deletes branches".into())),
        "stash" if has("drop") || has("clear") => out.push(Risk::Dangerous("deletes stashed changes".into())),
        "config" => out.push(Risk::Dangerous("changes Git configuration (hooks, aliases)".into())),
        "filter-branch" | "filter-repo" | "rebase" | "update-ref" | "reflog" | "gc" | "prune" => out.push(Risk::Dangerous("rewrites or prunes history".into())),
        "fetch" | "pull" | "clone" | "ls-remote" | "submodule" => out.push(Risk::Network("contacts a remote".into())),
        _ => {}
    }
    out
}

/// The text of a global / system install.
const GLOBAL_INSTALL: &str = "installs packages or programs outside the folder (for the whole user account or system)";

/// The sub-command of a tool: its first argument that is not an option (values of the
/// common value-taking options are skipped).
fn subcommand(args: &[String]) -> Option<&str> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if matches!(a, "-C" | "--config" | "--manifest-path" | "-Z" | "--color" | "--prefix" | "--cwd" | "--dir" | "-f" | "--file" | "--project") {
            i += 2;
            continue;
        }
        if !a.starts_with('-') && !a.starts_with('+') {
            return Some(a);
        }
        i += 1;
    }
    None
}

/// `host:path`, `user@host:path`, `rsync://…` (not a Windows drive `C:\x`, not `./a:b`).
fn is_remote_spec(a: &str) -> bool {
    if a.starts_with("rsync://") {
        return true;
    }
    match a.find(':') {
        Some(i) => i > 1 && !a[..i].contains('/') && !a[..i].contains('\\'),
        None => false,
    }
}

/// A file a command sends away: Dangerous when it is outside the folder or looks like a
/// secret.
fn sent_file_risk(f: &str, tilde: bool, ctx: &Ctx, verb: &str, whereto: &str) -> Option<Risk> {
    let shown = crate::policy::reveal(f);
    let p = resolve(f, tilde, ctx);
    if p.as_ref().is_none_or(|p| !ctx.roots.is_empty() && !inside(p, ctx)) {
        return Some(Risk::Dangerous(format!("{verb} {shown} {whereto} (a file outside the folder)")));
    }
    crate::policy::looks_secret(f).map(|g| Risk::Dangerous(format!("{verb} {shown} {whereto} (it may contain secrets: matches `{g}`)")))
}

/// `docker run` / `podman run`: a privileged container, the host's namespaces, or a mount
/// of a path outside the folder.
fn container_risks(args: &[String], targs: &[bool], ctx: &Ctx) -> Vec<Risk> {
    let mut out = Vec::new();
    for (k, a) in args.iter().enumerate() {
        if a == "--privileged" || a.starts_with("--pid=host") || a.starts_with("--net=host") || a.starts_with("--network=host") || a.starts_with("--cap-add") {
            out.push(Risk::Dangerous("gives the container access to this machine (privileged, host namespaces or capabilities)".into()));
        }
        let spec = match a.as_str() {
            "-v" | "--volume" | "--mount" => args.get(k + 1).map(|x| (x.as_str(), targs.get(k + 1).copied().unwrap_or(false))),
            _ => a.strip_prefix("--volume=").or_else(|| a.strip_prefix("--mount=")).map(|x| (x, x.starts_with('~'))),
        };
        if let Some((v, t)) = spec {
            let src = if v.contains("source=") || v.contains("src=") {
                v.split(',').find_map(|kv| kv.strip_prefix("source=").or_else(|| kv.strip_prefix("src="))).unwrap_or("")
            } else {
                v.split(':').next().unwrap_or("")
            };
            // a named volume (no `/`, `~`, `.`) stays inside the container engine
            if (src.starts_with('/') || src.starts_with('~') || src.starts_with('.') || src.get(1..3) == Some(":\\"))
                && resolve(src, t || src.starts_with('~'), ctx).is_none_or(|p| ctx.roots.is_empty() || !inside(&p, ctx))
            {
                out.push(Risk::Dangerous(format!("gives the container {} from outside the folder", crate::policy::reveal(src))));
            }
        }
    }
    out
}

// ------------------------------------------------------------------ paths

/// Resolve a target word to an absolute path (`~` / `~user` / relative to the working
/// directory or the first folder); None when it cannot be told (expansions).
fn resolve(word: &str, tilde: bool, ctx: &Ctx) -> Option<PathBuf> {
    if word.contains('$') || word.contains('%') {
        return None;
    }
    let w = word.replace('\\', "/");
    let p = if tilde && (w == "~" || w.starts_with("~/")) {
        let h = ctx.home.clone()?;
        if w == "~" { h } else { h.join(&w[2..]) }
    } else if tilde && w.starts_with('~') {
        // `~user`: another user's home, outside any folder of this user
        let user = w[1..].split('/').next().unwrap_or("");
        let base = ctx.home.as_ref().and_then(|h| h.parent().map(Path::to_path_buf)).unwrap_or_else(|| PathBuf::from("/home"));
        let rest = w[1 + user.len()..].trim_start_matches('/');
        let p = base.join(user);
        if rest.is_empty() { p } else { p.join(rest) }
    } else if is_absolute_word(&w) {
        PathBuf::from(&w)
    } else {
        let base = ctx.cwd.clone().or_else(|| ctx.roots.first().cloned())?;
        base.join(&w)
    };
    Some(normalize(&p))
}

/// Is a word of a command line an absolute path, whatever machine the editor runs on? The
/// command is the AGENT's host's: `/etc/passwd` is absolute also when the editor is a Windows
/// program (where `std::path` calls it relative), and `C:/x` also when it is a Linux one.
pub fn is_absolute_word(w: &str) -> bool {
    w.starts_with('/') || Path::new(w).is_absolute() || w.get(1..3) == Some(":/")
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

fn inside(p: &Path, ctx: &Ctx) -> bool {
    ctx.roots.iter().any(|r| p.starts_with(r))
}

/// A write to `target`: outside the folder, or to a control file inside it.
fn write_target_risk(target: &str, tilde: bool, ctx: &Ctx) -> Option<Risk> {
    if matches!(target, "/dev/null" | "/dev/stdout" | "/dev/stderr" | "/dev/tty" | "-" | "NUL" | "nul" | "$null") {
        return None;
    }
    let Some(p) = resolve(target, tilde, ctx) else {
        return Some(Risk::Unknown(format!("it writes to a file named only when it runs (`{}`)", crate::policy::reveal(target))));
    };
    if ctx.roots.is_empty() {
        // no folder known: any absolute / home target is outside of what Ferrum shows
        if tilde || is_absolute_word(target) {
            return Some(Risk::Dangerous(format!("writes to {}", crate::policy::reveal(target))));
        }
        return None;
    }
    match ctx.roots.iter().find(|r| p.starts_with(r)) {
        None => Some(Risk::Dangerous(format!("writes to {}, outside the folder", crate::policy::reveal(target)))),
        Some(r) => {
            let rel = p.strip_prefix(r).unwrap_or(&p);
            crate::manifest::control_reason(rel).map(|why| Risk::Dangerous(format!("writes {}: {why}", crate::policy::reveal(target))))
        }
    }
}

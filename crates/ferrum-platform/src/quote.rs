//! Command-line quoting for Windows (pure).
//!
//! Windows passes a child ONE command-line string; every program re-parses it. Two parsers
//! matter: the MSVC C runtime's (`CommandLineToArgvW`), used by almost every program, and
//! `cmd.exe`'s, used for batch files, which knows nothing of backslash escapes and expands
//! `%VAR%` (and `!VAR!` with delayed expansion) even inside quotes — the root of the
//! "BatBadBut" argument-injection class. [`msvcrt_arg`] quotes for the first;
//! [`batch_command_line`] builds a `cmd.exe /d /s /c` line for a batch file and REFUSES
//! arguments it cannot pass literally instead of trying to escape them.

/// Quote one argument for `CommandLineToArgvW` / the MSVC CRT.
pub fn msvcrt_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
                continue;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                out.push(c);
                continue;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// A program path quoted for the start of a command line. Program names are parsed
/// differently from arguments (no escapes; the first `"` pair or the first space ends
/// it), so a path with a `"` cannot be expressed and is refused.
pub fn program(path: &str) -> Result<String, String> {
    if path.contains('"') || path.contains(['\r', '\n', '\0']) {
        return Err(format!("the program path `{path}` cannot be quoted safely"));
    }
    Ok(format!("\"{path}\""))
}

/// Characters a batch-file argument may not contain: `cmd.exe` expands `%` / `!` even
/// inside quotes, a `"` toggles its quoting state, and line breaks end the command.
fn batch_unsafe(c: char) -> bool {
    matches!(c, '%' | '!' | '"' | '\r' | '\n' | '\0')
}

/// The arguments for `cmd.exe` that run `script` (a `.bat` / `.cmd` path) with `args`
/// passed literally: `/d /s /c ""<script>" "arg1" ..."`. `/d` skips AutoRun commands from
/// the registry, `/s` makes `cmd` strip exactly the outer quote pair. Every argument is
/// quoted (so `&`, `|`, `<`, `>`, `^`, `(`, `)` are literal); one that contains `%`, `!`,
/// `"` or a line break is refused, as is a script path containing them.
pub fn batch_command_line(script: &str, args: &[String]) -> Result<String, String> {
    if script.chars().any(batch_unsafe) {
        return Err(format!("the batch file path `{script}` contains characters cmd.exe would interpret"));
    }
    let mut line = format!("/d /s /c \"\"{script}\"");
    for a in args {
        if let Some(c) = a.chars().find(|c| batch_unsafe(*c)) {
            return Err(format!("the argument `{a}` cannot be passed to a batch file safely (it contains {c:?})"));
        }
        // A trailing backslash would not escape the closing quote for cmd, but the batch
        // file's own %1 parsing could still see `\"`: double it.
        let a = if a.ends_with('\\') { format!("{a}\\") } else { a.clone() };
        line.push_str(" \"");
        line.push_str(&a);
        line.push('"');
    }
    line.push('"');
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msvcrt_rules() {
        let t = [
            ("abc", "abc"),
            ("", "\"\""),
            ("a b", "\"a b\""),
            ("C:\\Program Files\\", "\"C:\\Program Files\\\\\""),
            ("a\\b", "a\\b"),
            ("a\"b", "\"a\\\"b\""),
            ("a\\\"b", "\"a\\\\\\\"b\""),
            ("tab\there", "\"tab\there\""),
        ];
        for (i, o) in t {
            assert_eq!(msvcrt_arg(i), o, "{i:?}");
        }
    }

    #[test]
    fn program_paths() {
        assert_eq!(program(r"C:\Program Files\PowerShell\7\pwsh.exe").unwrap(), r#""C:\Program Files\PowerShell\7\pwsh.exe""#);
        assert!(program("C:\\a\"b.exe").is_err());
    }

    #[test]
    fn batch_lines_quote_everything_and_refuse_expansions() {
        let l = batch_command_line(r"C:\tools\x.cmd", &["a b".into(), "&calc".into(), "C:\\dir\\".into(), "^|<>()".into()]).unwrap();
        assert_eq!(l, r#"/d /s /c ""C:\tools\x.cmd" "a b" "&calc" "C:\dir\\" "^|<>()"""#);
        for bad in ["%PATH%", "!x!", "a\"&calc", "line\r\nnext"] {
            assert!(batch_command_line(r"C:\x.bat", &[bad.into()]).is_err(), "{bad:?}");
        }
        assert!(batch_command_line(r"C:\%x%\a.bat", &[]).is_err());
        assert_eq!(batch_command_line(r"C:\x.bat", &[]).unwrap(), r#"/d /s /c ""C:\x.bat"""#);
    }
}

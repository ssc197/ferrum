//! A small TOML reader for Codex's `config.toml` (tables, dotted / quoted keys, strings,
//! numbers, booleans, arrays, inline tables, arrays of tables). Enough to list
//! `[mcp_servers.<name>]` and `[projects."<path>"]`; anything it cannot read is an error the
//! view shows (it never guesses).

use serde_json::{Map, Value};

pub struct Doc {
    pub value: Value,
    /// Every table header: its key path and 1-based line.
    pub headers: Vec<(Vec<String>, u32)>,
}

impl Doc {
    pub fn get(&self, k: &str) -> Option<&Value> {
        self.value.get(k)
    }
}

struct P<'a> {
    s: &'a [u8],
    i: usize,
    line: u32,
}

impl P<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }
    fn ws(&mut self) {
        while let Some(c) = self.peek() {
            if c == b' ' || c == b'\t' {
                self.i += 1;
            } else {
                break;
            }
        }
    }
    /// Whitespace, newlines and comments (inside arrays).
    fn ws_nl(&mut self) {
        loop {
            self.ws();
            match self.peek() {
                Some(b'\n') => {
                    self.i += 1;
                    self.line += 1;
                }
                Some(b'\r') => self.i += 1,
                Some(b'#') => self.comment(),
                _ => break,
            }
        }
    }
    fn comment(&mut self) {
        while let Some(c) = self.peek() {
            if c == b'\n' {
                break;
            }
            self.i += 1;
        }
    }
    fn err<T>(&self, m: &str) -> Result<T, String> {
        Err(format!("line {}: {m}", self.line))
    }
    fn eol(&mut self) -> Result<(), String> {
        self.ws();
        if self.peek() == Some(b'#') {
            self.comment();
        }
        match self.peek() {
            None => Ok(()),
            Some(b'\r') | Some(b'\n') => Ok(()),
            _ => self.err("unexpected text after a value"),
        }
    }
    fn key_part(&mut self) -> Result<String, String> {
        self.ws();
        match self.peek() {
            Some(b'"') => self.basic_string(),
            Some(b'\'') => self.literal_string(),
            _ => {
                let st = self.i;
                while let Some(c) = self.peek() {
                    if c.is_ascii_alphanumeric() || c == b'_' || c == b'-' {
                        self.i += 1;
                    } else {
                        break;
                    }
                }
                if st == self.i {
                    return self.err("expected a key");
                }
                Ok(String::from_utf8_lossy(&self.s[st..self.i]).into_owned())
            }
        }
    }
    fn key(&mut self) -> Result<Vec<String>, String> {
        let mut v = vec![self.key_part()?];
        loop {
            self.ws();
            if self.peek() == Some(b'.') {
                self.i += 1;
                v.push(self.key_part()?);
            } else {
                return Ok(v);
            }
        }
    }
    fn basic_string(&mut self) -> Result<String, String> {
        if self.s[self.i..].starts_with(b"\"\"\"") {
            self.i += 3;
            if self.peek() == Some(b'\n') {
                self.i += 1;
                self.line += 1;
            }
            let mut out = Vec::new();
            loop {
                if self.s[self.i..].starts_with(b"\"\"\"") {
                    self.i += 3;
                    return Ok(String::from_utf8_lossy(&out).into_owned());
                }
                match self.peek() {
                    None => return self.err("unterminated string"),
                    Some(b'\\') => {
                        let c = self.escape()?;
                        out.extend(c.to_string().as_bytes());
                    }
                    Some(c) => {
                        if c == b'\n' {
                            self.line += 1;
                        }
                        out.push(c);
                        self.i += 1;
                    }
                }
            }
        }
        self.i += 1;
        let mut out = Vec::new();
        loop {
            match self.peek() {
                None | Some(b'\n') => return self.err("unterminated string"),
                Some(b'"') => {
                    self.i += 1;
                    return Ok(String::from_utf8_lossy(&out).into_owned());
                }
                Some(b'\\') => {
                    let c = self.escape()?;
                    out.extend(c.to_string().as_bytes());
                }
                Some(c) => {
                    out.push(c);
                    self.i += 1;
                }
            }
        }
    }
    fn escape(&mut self) -> Result<char, String> {
        self.i += 1;
        let c = self.peek().ok_or("line ?: bad escape")?;
        self.i += 1;
        Ok(match c {
            b'n' => '\n',
            b't' => '\t',
            b'r' => '\r',
            b'"' => '"',
            b'\\' => '\\',
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'u' | b'U' => {
                let n = if c == b'u' { 4 } else { 8 };
                let hex = std::str::from_utf8(self.s.get(self.i..self.i + n).unwrap_or(b"")).unwrap_or("").to_string();
                self.i += n;
                u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32).ok_or_else(|| format!("line {}: bad unicode escape", self.line))?
            }
            _ => return self.err("bad escape"),
        })
    }
    fn literal_string(&mut self) -> Result<String, String> {
        if self.s[self.i..].starts_with(b"'''") {
            self.i += 3;
            let st = self.i;
            while !self.s[self.i..].starts_with(b"'''") {
                match self.peek() {
                    None => return self.err("unterminated string"),
                    Some(b'\n') => self.line += 1,
                    _ => {}
                }
                self.i += 1;
            }
            let v = String::from_utf8_lossy(&self.s[st..self.i]).into_owned();
            self.i += 3;
            return Ok(v.strip_prefix('\n').map(str::to_string).unwrap_or(v));
        }
        self.i += 1;
        let st = self.i;
        loop {
            match self.peek() {
                None | Some(b'\n') => return self.err("unterminated string"),
                Some(b'\'') => {
                    let v = String::from_utf8_lossy(&self.s[st..self.i]).into_owned();
                    self.i += 1;
                    return Ok(v);
                }
                _ => self.i += 1,
            }
        }
    }
    fn value(&mut self) -> Result<Value, String> {
        self.ws();
        match self.peek() {
            Some(b'"') => self.basic_string().map(Value::String),
            Some(b'\'') => self.literal_string().map(Value::String),
            Some(b'[') => {
                self.i += 1;
                let mut a = Vec::new();
                loop {
                    self.ws_nl();
                    if self.peek() == Some(b']') {
                        self.i += 1;
                        return Ok(Value::Array(a));
                    }
                    a.push(self.value()?);
                    self.ws_nl();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b']') => {}
                        _ => return self.err("expected , or ] in an array"),
                    }
                }
            }
            Some(b'{') => {
                self.i += 1;
                let mut m = Map::new();
                loop {
                    self.ws();
                    if self.peek() == Some(b'}') {
                        self.i += 1;
                        return Ok(Value::Object(m));
                    }
                    let k = self.key()?;
                    self.ws();
                    if self.peek() != Some(b'=') {
                        return self.err("expected = in an inline table");
                    }
                    self.i += 1;
                    let v = self.value()?;
                    insert(&mut m, &k, v).map_err(|e| format!("line {}: {e}", self.line))?;
                    self.ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {}
                        _ => return self.err("expected , or } in an inline table"),
                    }
                }
            }
            _ => {
                let st = self.i;
                while let Some(c) = self.peek() {
                    if c == b',' || c == b']' || c == b'}' || c == b'\n' || c == b'\r' || c == b'#' {
                        break;
                    }
                    self.i += 1;
                }
                let raw = String::from_utf8_lossy(&self.s[st..self.i]).trim().to_string();
                match raw.as_str() {
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    "" => self.err("expected a value"),
                    r => {
                        let n = r.replace('_', "");
                        if let Ok(i) = n.parse::<i64>() {
                            Ok(Value::from(i))
                        } else if let Ok(f) = n.parse::<f64>() {
                            Ok(serde_json::Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null))
                        } else if r.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                            // dates / times: kept as text
                            Ok(Value::String(r.to_string()))
                        } else {
                            self.err(&format!("cannot read the value `{}`", r.chars().take(40).collect::<String>()))
                        }
                    }
                }
            }
        }
    }
}

fn insert(m: &mut Map<String, Value>, key: &[String], v: Value) -> Result<(), String> {
    let (last, path) = key.split_last().ok_or("empty key")?;
    let mut cur = m;
    for k in path {
        let e = cur.entry(k.clone()).or_insert_with(|| Value::Object(Map::new()));
        cur = match e {
            Value::Object(o) => o,
            _ => return Err(format!("`{k}` is not a table")),
        };
    }
    if cur.contains_key(last) {
        return Err(format!("`{last}` is defined twice"));
    }
    cur.insert(last.clone(), v);
    Ok(())
}

/// The table at `path` (created), or the last element of an array of tables.
fn table<'a>(m: &'a mut Map<String, Value>, path: &[String]) -> Result<&'a mut Map<String, Value>, String> {
    let mut cur = m;
    for k in path {
        let e = cur.entry(k.clone()).or_insert_with(|| Value::Object(Map::new()));
        cur = match e {
            Value::Object(o) => o,
            Value::Array(a) => match a.last_mut() {
                Some(Value::Object(o)) => o,
                _ => return Err(format!("`{k}` is not a table")),
            },
            _ => return Err(format!("`{k}` is not a table")),
        };
    }
    Ok(cur)
}

pub fn parse(text: &str) -> Result<Doc, String> {
    let mut p = P { s: text.as_bytes(), i: 0, line: 1 };
    let mut root = Map::new();
    let mut cur: Vec<String> = Vec::new();
    let mut headers = Vec::new();
    loop {
        p.ws_nl();
        let Some(c) = p.peek() else { break };
        if c == b'[' {
            let array = p.s[p.i..].starts_with(b"[[");
            p.i += if array { 2 } else { 1 };
            let k = p.key()?;
            p.ws();
            let close: &[u8] = if array { b"]]" } else { b"]" };
            if !p.s[p.i..].starts_with(close) {
                return p.err("expected ] after a table name");
            }
            p.i += close.len();
            headers.push((k.clone(), p.line));
            if array {
                let (last, parent) = k.split_last().ok_or("empty table name")?;
                let t = table(&mut root, parent).map_err(|e| format!("line {}: {e}", p.line))?;
                let e = t.entry(last.clone()).or_insert_with(|| Value::Array(Vec::new()));
                match e {
                    Value::Array(a) => a.push(Value::Object(Map::new())),
                    _ => return p.err("not an array of tables"),
                }
            } else {
                table(&mut root, &k).map_err(|e| format!("line {}: {e}", p.line))?;
            }
            cur = k;
            p.eol()?;
            continue;
        }
        let k = p.key()?;
        p.ws();
        if p.peek() != Some(b'=') {
            return p.err("expected =");
        }
        p.i += 1;
        let v = p.value()?;
        let line = p.line;
        let t = table(&mut root, &cur).map_err(|e| format!("line {line}: {e}"))?;
        insert(t, &k, v).map_err(|e| format!("line {line}: {e}"))?;
        p.eol()?;
    }
    Ok(Doc { value: Value::Object(root), headers })
}

/// `[mcp_servers.<name>]` entries: name -> (line of the header, definition).
pub fn mcp_servers(doc: &Doc) -> Vec<(String, (u32, Value))> {
    let Some(m) = doc.value.get("mcp_servers").and_then(Value::as_object) else { return Vec::new() };
    m.iter()
        .map(|(name, def)| {
            let line = doc.headers.iter().find(|(k, _)| k.len() == 2 && k[0] == "mcp_servers" && &k[1] == name).map(|h| h.1).unwrap_or(0);
            (name.clone(), (line, def.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_codex_config() {
        let t = r#"
model = "o3" # comment
[projects."/home/u/repo"]
trust_level = "trusted"

[mcp_servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github",
  'x']
env = { GITHUB_TOKEN = "abc", "X.Y" = "1" }
enabled = false
startup_timeout_sec = 20

[mcp_servers.github.tools.list]
approval = "never"

[mcp_servers.docs]
url = "https://example.com/mcp"
[[profiles.list]]
a = 1
"#;
        let d = parse(t).unwrap();
        assert_eq!(d.value["projects"]["/home/u/repo"]["trust_level"], "trusted");
        let s = mcp_servers(&d);
        assert_eq!(s.len(), 2);
        let gh = &s.iter().find(|x| x.0 == "github").unwrap().1;
        assert_eq!(gh.0, 6);
        assert_eq!(gh.1["args"][2], "x");
        assert_eq!(gh.1["env"]["GITHUB_TOKEN"], "abc");
        assert_eq!(gh.1["enabled"], false);
        assert!(parse("a = \n").is_err());
        assert!(parse("[a]\nb=1\nb=2").is_err());
        assert!(parse("x = 'unterminated").is_err());
    }
}

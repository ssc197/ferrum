//! MCP server definitions (Claude Code's JSON shape: `type`, `command`, `args`, `env`,
//! `url`, `headers`), the hash an enable decision is bound to, the `--mcp-config` document of
//! a Claude launch, secrets (detection, masking, `${VAR}` references), the paste parser
//! ("MCP: Add Server..."), the agent CLIs' argument lists and text edits of `.mcp.json`.

use super::{Agent, Inventory, Item, LaunchCtx, Scope, Section, State, is_reserved_mcp_name, state_of};
use serde_json::{Map, Value, json};

/// One server definition, as the agent's configuration spells it (Claude Code's shape).
#[derive(Clone, Debug, PartialEq)]
pub struct McpDef {
    pub value: Value,
}

impl McpDef {
    /// Codex's `[mcp_servers.x]` table in Claude Code's shape (`url` -> http).
    pub fn from_codex(t: &Value) -> McpDef {
        let mut m = Map::new();
        if let Some(u) = t.get("url") {
            m.insert("type".into(), json!("http"));
            m.insert("url".into(), u.clone());
        }
        for k in ["command", "args", "env", "cwd"] {
            if let Some(v) = t.get(k) {
                m.insert(k.into(), v.clone());
            }
        }
        if let Some(h) = t.get("http_headers") {
            m.insert("headers".into(), h.clone());
        }
        McpDef { value: Value::Object(m) }
    }

    pub fn transport(&self) -> &str {
        match self.value.get("type").and_then(Value::as_str) {
            Some("http") | Some("streamable-http") => "http",
            Some("sse") => "sse",
            Some("ws") => "ws",
            Some("stdio") | None => {
                if self.value.get("url").is_some() && self.value.get("command").is_none() {
                    "url without type"
                } else {
                    "stdio"
                }
            }
            Some(_) => "unknown",
        }
    }

    pub fn is_stdio(&self) -> bool {
        self.transport() == "stdio"
    }

    pub fn command(&self) -> Option<&str> {
        self.value.get("command").and_then(Value::as_str)
    }

    pub fn args(&self) -> Vec<String> {
        self.value.get("args").and_then(Value::as_array).map(|a| a.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect()).unwrap_or_default()
    }

    pub fn url(&self) -> Option<&str> {
        self.value.get("url").and_then(Value::as_str)
    }

    /// (key, value) of `env`.
    pub fn env(&self) -> Vec<(String, String)> {
        obj_pairs(self.value.get("env"))
    }

    pub fn headers(&self) -> Vec<(String, String)> {
        obj_pairs(self.value.get("headers"))
    }

    /// Why the definition cannot work (`None`: fine).
    pub fn problem(&self) -> Option<String> {
        if !self.value.is_object() {
            return Some("the definition is not an object".into());
        }
        match self.transport() {
            "stdio" if self.command().is_none_or(str::is_empty) => Some("no \"command\"".into()),
            "url without type" => Some("has a \"url\" but no \"type\" (Claude Code reads it as a stdio server)".into()),
            "unknown" => Some(format!("unknown \"type\": {}", self.value.get("type").map(|t| t.to_string()).unwrap_or_default())),
            "http" | "sse" | "ws" if self.url().is_none_or(str::is_empty) => Some("no \"url\"".into()),
            _ => None,
        }
    }

    /// The SHA-256 (hex) of the canonical definition (keys sorted; serde_json's map is
    /// ordered): what an enable decision is bound to.
    pub fn hash(&self) -> String {
        crate::sha256::hex(&crate::sha256::sha256(self.value.to_string().as_bytes()))
    }

    /// One line for the view: the command line or URL (env values never shown).
    pub fn summary(&self) -> String {
        let s = if self.is_stdio() {
            let mut w = vec![self.command().unwrap_or("").to_string()];
            w.extend(self.args());
            w.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ")
        } else {
            self.url().unwrap_or("").to_string()
        };
        s.chars().take(300).collect()
    }

    /// Env / header entries whose value looks like a secret and is a literal (not a
    /// `${VAR}` reference): (where: "env" / "headers", key).
    pub fn literal_secrets(&self) -> Vec<(&'static str, String)> {
        let mut v = Vec::new();
        for (k, val) in self.env() {
            if is_secret(&k, &val) && !is_reference(&val) {
                v.push(("env", k));
            }
        }
        for (k, val) in self.headers() {
            if is_secret(&k, &val) && !is_reference(&val) {
                v.push(("headers", k));
            }
        }
        v
    }

    /// The definition with every literal secret replaced by a `${VAR}` reference (env: the
    /// key itself; a header: `<NAME>_<HEADER>` upper-cased, keeping a `Bearer ` prefix), and
    /// the (variable, value) pairs that were taken out.
    pub fn with_references(&self, server: &str) -> (McpDef, Vec<(String, String)>) {
        let mut out = self.value.clone();
        let mut taken = Vec::new();
        for (k, val) in self.env() {
            if is_secret(&k, &val) && !is_reference(&val) {
                out["env"][&k] = json!(format!("${{{k}}}"));
                taken.push((k, val));
            }
        }
        for (k, val) in self.headers() {
            if is_secret(&k, &val) && !is_reference(&val) {
                let var = env_name(&format!("{server}_{k}"));
                let (prefix, _) = if let Some(r) = val.strip_prefix("Bearer ") { ("Bearer ", r) } else { ("", val.as_str()) };
                out["headers"][&k] = json!(format!("{prefix}${{{var}}}"));
                taken.push((var, val.strip_prefix(prefix).unwrap_or(&val).to_string()));
            }
        }
        (McpDef { value: out }, taken)
    }

    /// The definition for display: secret values masked.
    pub fn masked(&self) -> Value {
        let mut v = self.value.clone();
        for (where_, k) in self.literal_secrets() {
            v[where_][&k] = json!(MASK);
        }
        v
    }
}

pub const MASK: &str = "••••••••";

fn obj_pairs(v: Option<&Value>) -> Vec<(String, String)> {
    v.and_then(Value::as_object).map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))).collect()).unwrap_or_default()
}

/// `${VAR}` / `${VAR:-default}` / `$VAR`.
pub fn is_reference(v: &str) -> bool {
    let t = v.trim().strip_prefix("Bearer ").unwrap_or(v.trim());
    t.starts_with("${") && t.ends_with('}') || (t.starts_with('$') && t.len() > 1 && t[1..].chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

fn env_name(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect()
}

/// A name that says secret (TOKEN, KEY, SECRET, PASSWORD, ...), or a value that looks like
/// one (long, high entropy, no spaces).
pub fn is_secret(name: &str, value: &str) -> bool {
    let n = name.to_ascii_uppercase();
    let by_name = ["TOKEN", "KEY", "SECRET", "PASSWORD", "PASSWD", "PWD", "CREDENTIAL", "CREDENTIALS", "AUTH", "AUTHORIZATION", "COOKIE", "SESSION", "PAT"].iter().any(|w| n.split(|c: char| !c.is_ascii_alphanumeric()).any(|part| part == *w || part.ends_with(w) && *w != "PAT" && *w != "PWD"));
    by_name || looks_random(value)
}

/// High entropy: at least 20 characters without spaces, three character classes and more
/// than 3.5 bits of entropy per character (`ghp_…`, `sk-…`, base64 keys).
pub fn looks_random(v: &str) -> bool {
    let v = v.strip_prefix("Bearer ").unwrap_or(v);
    if v.len() < 20 || v.contains(char::is_whitespace) || v.contains("://") || v.starts_with('/') {
        return false;
    }
    let classes = [v.chars().any(|c| c.is_ascii_lowercase()), v.chars().any(|c| c.is_ascii_uppercase()), v.chars().any(|c| c.is_ascii_digit()), v.chars().any(|c| !c.is_ascii_alphanumeric())].iter().filter(|b| **b).count();
    if classes < 3 {
        return false;
    }
    let mut counts = std::collections::HashMap::new();
    for c in v.chars() {
        *counts.entry(c).or_insert(0usize) += 1;
    }
    let n = v.chars().count() as f64;
    let h: f64 = counts.values().map(|&c| {
        let p = c as f64 / n;
        -p * p.log2()
    }).sum();
    h > 3.5
}

/// Shell-quote one word for display.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:@=+,%".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

// ------------------------------------------------------------------- the Claude launch

/// Defence in depth, whatever `state_of` says: Ferrum's own server name and its `ferrum__` prefix (exact, case-sensitive)
/// and an in-process (`"type": "sdk"`) definition never go in the launch document.
pub fn never_launched(it: &Item) -> bool {
    is_reserved_mcp_name(&it.name) || it.mcp.as_ref().is_some_and(|d| d.value.get("type").and_then(Value::as_str) == Some("sdk"))
}

/// The `--mcp-config` document for a Claude Code launch with Ferrum's safe launch on:
/// exactly the Claude MCP servers whose state is Active (the user's own User / Local
/// servers unless turned off, the project servers the user turned on whose definition is
/// unchanged). `None`: nothing to pass (then `--strict-mcp-config` alone = no server).
pub fn claude_launch_config(inv: &Inventory, ctx: &LaunchCtx) -> Option<Value> {
    if ctx.claude_project_settings || !ctx.trusted {
        return None;
    }
    let mut servers = Map::new();
    for it in inv.items.iter().filter(|i| i.agent == Agent::Claude && i.section == Section::Mcp) {
        if !never_launched(it)
            && state_of(inv, it, ctx) == State::Active
            && let Some(d) = &it.mcp
        {
            servers.insert(it.name.clone(), d.value.clone());
        }
    }
    (!servers.is_empty()).then(|| json!({ "mcpServers": servers }))
}

/// What the project-configuration gate's key gets for the enabled project servers: their
/// names and definition hashes (a change of the set asks again).
pub fn enabled_digest(inv: &Inventory, ctx: &LaunchCtx) -> Option<String> {
    let on: Vec<String> = inv
        .items
        .iter()
        .filter(|i| i.agent == Agent::Claude && i.section == Section::Mcp && i.scope == Scope::Project)
        .filter(|i| state_of(inv, i, ctx) == State::Active)
        .filter_map(|i| Some(format!("{}={}", i.name, i.mcp.as_ref()?.hash())))
        .collect();
    (!on.is_empty() && !ctx.claude_project_settings).then(|| crate::sha256::hex(&crate::sha256::sha256(on.join("\n").as_bytes()))[..16].to_string())
}

// ------------------------------------------------------------------------- paste parser

/// A server the user is adding (from a paste or the form).
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub name: String,
    pub def: McpDef,
    /// A scope named by the pasted command (`--scope`).
    pub scope: Option<Scope>,
    /// What kind of paste it was (shown in the form).
    pub kind: &'static str,
}

/// Split a command line into words (single / double quotes, backslash escapes).
pub fn split_words(s: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut have = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                have = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(x) => cur.push(x),
                        None => return Err("unterminated ' quote".into()),
                    }
                }
            }
            '"' => {
                have = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(x) if "\"\\$`".contains(x) => cur.push(x),
                            Some(x) => {
                                cur.push('\\');
                                cur.push(x);
                            }
                            None => return Err("unterminated \" quote".into()),
                        },
                        Some(x) => cur.push(x),
                        None => return Err("unterminated \" quote".into()),
                    }
                }
            }
            '\\' => match chars.next() {
                Some('\n') => {}
                Some(x) => {
                    cur.push(x);
                    have = true;
                }
                None => {}
            },
            c if c.is_whitespace() => {
                if have {
                    out.push(std::mem::take(&mut cur));
                    have = false;
                }
            }
            c => {
                cur.push(c);
                have = true;
            }
        }
    }
    if have {
        out.push(cur);
    }
    Ok(out)
}

/// A name for a server from its package / image / host.
pub fn suggest_name(def: &McpDef) -> String {
    let clean = |s: &str| -> String {
        let s = s.rsplit('/').next().unwrap_or(s);
        let s = s.split('@').next().unwrap_or(s);
        let s = s.split(':').next().unwrap_or(s);
        let s = s.trim_start_matches("mcp-server-").trim_start_matches("server-").trim_end_matches("-mcp-server").trim_end_matches("-mcp").trim_start_matches("mcp-");
        let n: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' }).collect();
        n.trim_matches('-').chars().take(40).collect()
    };
    if let Some(u) = def.url() {
        let host = u.split("://").nth(1).unwrap_or(u).split(['/', ':']).next().unwrap_or("");
        let parts: Vec<&str> = host.split('.').filter(|p| !["mcp", "www", "api", "com", "dev", "io", "ai", "app", "net", "org"].contains(p)).collect();
        let n = clean(parts.first().copied().unwrap_or("server"));
        return if n.is_empty() { "server".into() } else { n };
    }
    let args = def.args();
    let cmd = def.command().unwrap_or("");
    let base = cmd.rsplit(['/', '\\']).next().unwrap_or(cmd);
    let pick = match base {
        "npx" | "bunx" | "pnpx" | "uvx" | "pipx" => args.iter().find(|a| !a.starts_with('-') && *a != "run" && *a != "dlx"),
        "docker" | "podman" => {
            // the image: the first word after `run` that is not an option or its value
            let mut it = args.iter().skip_while(|a| *a != "run").skip(1);
            let mut img = None;
            while let Some(a) = it.next() {
                if a.starts_with('-') {
                    if ["-e", "--env", "-v", "--volume", "--name", "-p", "--network", "--env-file", "-w", "--mount"].contains(&a.as_str()) {
                        it.next();
                    }
                    continue;
                }
                img = Some(a);
                break;
            }
            img
        }
        "npm" | "pnpm" | "yarn" => args.iter().rev().find(|a| !a.starts_with('-')),
        "node" | "python" | "python3" | "deno" | "bun" => args.iter().find(|a| !a.starts_with('-')),
        _ => None,
    };
    let n = clean(pick.map(String::as_str).unwrap_or(base));
    let n = n.trim_end_matches(".js").trim_end_matches(".py").to_string();
    if n.is_empty() { "server".into() } else { n }
}

fn parse_env_pair(s: &str) -> Option<(String, String)> {
    let (k, v) = s.split_once('=')?;
    (!k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')).then(|| (k.to_string(), v.to_string()))
}

fn stdio(command: &str, args: &[String], env: &[(String, String)]) -> McpDef {
    let mut m = Map::new();
    m.insert("type".into(), json!("stdio"));
    m.insert("command".into(), json!(command));
    m.insert("args".into(), json!(args));
    if !env.is_empty() {
        m.insert("env".into(), Value::Object(env.iter().map(|(k, v)| (k.clone(), json!(v))).collect()));
    }
    McpDef { value: Value::Object(m) }
}

fn remote(transport: &str, url: &str, headers: &[(String, String)]) -> McpDef {
    let mut m = Map::new();
    m.insert("type".into(), json!(transport));
    m.insert("url".into(), json!(url));
    if !headers.is_empty() {
        m.insert("headers".into(), Value::Object(headers.iter().map(|(k, v)| (k.clone(), json!(v))).collect()));
    }
    McpDef { value: Value::Object(m) }
}

fn guess_url_transport(url: &str) -> &'static str {
    if url.trim_end_matches('/').ends_with("/sse") { "sse" } else { "http" }
}

/// Parse what the user pasted: a shell command line (`npx -y @x/server-github`, leading
/// `VAR=value` assignments become env), a URL, a `claude mcp add …` / `claude mcp add-json …`
/// / `codex mcp add …` line, or JSON (`{"mcpServers": {...}}`, VS Code's `{"servers": {...}}`,
/// `{"name": {def}}` or one definition). Several servers in one JSON: all of them.
pub fn parse_paste(text: &str) -> Result<Vec<Draft>, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err("Paste a command, a URL or JSON.".into());
    }
    if t.starts_with('{') {
        return parse_json_paste(t);
    }
    if (t.starts_with("http://") || t.starts_with("https://")) && !t.contains(char::is_whitespace) {
        let d = remote(guess_url_transport(t), t, &[]);
        return Ok(vec![Draft { name: suggest_name(&d), def: d, scope: None, kind: "URL" }]);
    }
    let words = split_words(&t.replace("\\\n", " "))?;
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    match w.as_slice() {
        ["claude", "mcp", "add-json", rest @ ..] => {
            let mut scope = None;
            let mut pos = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "-s" | "--scope" => {
                        scope = rest.get(i + 1).and_then(|s| Scope::parse(s));
                        i += 2;
                    }
                    a if a.starts_with("--scope=") => {
                        scope = Scope::parse(&a[8..]);
                        i += 1;
                    }
                    a if a.starts_with('-') && a != "-" => i += 1,
                    a => {
                        pos.push(a);
                        i += 1;
                    }
                }
            }
            let [name, json_text] = pos.as_slice() else { return Err("`claude mcp add-json` needs a name and the JSON".into()) };
            let v: Value = serde_json::from_str(json_text).map_err(|e| format!("the JSON is not valid: {e}"))?;
            Ok(vec![Draft { name: name.to_string(), def: McpDef { value: v }, scope, kind: "claude mcp add-json" }])
        }
        ["claude", "mcp", "add", rest @ ..] => parse_claude_add(rest),
        ["codex", "mcp", "add", rest @ ..] => parse_codex_add(rest),
        _ => {
            let mut env = Vec::new();
            let mut i = 0;
            while i < w.len() && let Some(p) = parse_env_pair(w[i]) {
                env.push(p);
                i += 1;
            }
            if w.get(i) == Some(&"env") {
                i += 1;
                while i < w.len() && let Some(p) = parse_env_pair(w[i]) {
                    env.push(p);
                    i += 1;
                }
            }
            let Some(cmd) = w.get(i) else { return Err("no command".into()) };
            let args: Vec<String> = w[i + 1..].iter().map(|s| s.to_string()).collect();
            let d = stdio(cmd, &args, &env);
            Ok(vec![Draft { name: suggest_name(&d), def: d, scope: None, kind: "command" }])
        }
    }
}

fn parse_claude_add(rest: &[&str]) -> Result<Vec<Draft>, String> {
    let (mut scope, mut transport, mut env, mut headers, mut pos) = (None, None::<String>, Vec::new(), Vec::new(), Vec::<String>::new());
    let mut i = 0;
    let mut after_dashes = false;
    while i < rest.len() {
        let a = rest[i];
        if after_dashes {
            pos.push(a.to_string());
            i += 1;
            continue;
        }
        let val = |i: usize| rest.get(i + 1).map(|s| s.to_string()).ok_or_else(|| format!("`{a}` needs a value"));
        match a {
            "--" => after_dashes = true,
            "-s" | "--scope" => {
                scope = Scope::parse(&val(i)?);
                i += 1;
            }
            "-t" | "--transport" => {
                transport = Some(val(i)?);
                i += 1;
            }
            "-e" | "--env" => {
                // variadic: KEY=value words until the next option
                while let Some(p) = rest.get(i + 1).and_then(|s| parse_env_pair(s)) {
                    env.push(p);
                    i += 1;
                }
            }
            "-H" | "--header" => {
                let h = val(i)?;
                if let Some((k, v)) = h.split_once(':') {
                    headers.push((k.trim().to_string(), v.trim().to_string()));
                }
                i += 1;
            }
            "--client-id" | "--callback-port" => i += 1,
            a if a.starts_with("--scope=") => scope = Scope::parse(&a[8..]),
            a if a.starts_with("--transport=") => transport = Some(a[12..].to_string()),
            a if a.starts_with('-') && pos.len() < 2 => {}
            a => pos.push(a.to_string()),
        }
        i += 1;
    }
    let Some(name) = pos.first().cloned() else { return Err("`claude mcp add` needs a name".into()) };
    let Some(target) = pos.get(1).cloned() else { return Err("`claude mcp add` needs a command or URL".into()) };
    let t = transport.unwrap_or_else(|| "stdio".into());
    let def = if t == "http" || t == "sse" { remote(&t, &target, &headers) } else { stdio(&target, &pos[2..], &env) };
    Ok(vec![Draft { name, def, scope, kind: "claude mcp add" }])
}

fn parse_codex_add(rest: &[&str]) -> Result<Vec<Draft>, String> {
    let (mut env, mut url, mut pos) = (Vec::new(), None, Vec::<String>::new());
    let mut i = 0;
    let mut cmd = Vec::new();
    while i < rest.len() {
        let a = rest[i];
        match a {
            "--" => {
                cmd = rest[i + 1..].iter().map(|s| s.to_string()).collect();
                break;
            }
            "--env" => {
                if let Some(p) = rest.get(i + 1).and_then(|s| parse_env_pair(s)) {
                    env.push(p);
                }
                i += 1;
            }
            "--url" => {
                url = rest.get(i + 1).map(|s| s.to_string());
                i += 1;
            }
            a if a.starts_with('-') => {
                if ["-c", "--config", "--bearer-token-env-var", "--oauth-client-id", "--oauth-resource", "--enable", "--disable"].contains(&a) {
                    i += 1;
                }
            }
            a => pos.push(a.to_string()),
        }
        i += 1;
    }
    let Some(name) = pos.first().cloned() else { return Err("`codex mcp add` needs a name".into()) };
    let def = match (url, cmd.split_first()) {
        (Some(u), _) => remote("http", &u, &[]),
        (None, Some((c, a))) => stdio(c, a, &env),
        (None, None) => return Err("`codex mcp add` needs `--url` or `-- <command>`".into()),
    };
    Ok(vec![Draft { name, def, scope: None, kind: "codex mcp add" }])
}

fn parse_json_paste(t: &str) -> Result<Vec<Draft>, String> {
    let v: Value = serde_json::from_str(t).map_err(|e| format!("the JSON is not valid: {e}"))?;
    let obj = v.as_object().ok_or("the JSON is not an object")?;
    let looks_def = |o: &Value| o.get("command").is_some() || o.get("url").is_some() || o.get("type").is_some();
    if looks_def(&v) {
        let d = McpDef { value: v.clone() };
        return Ok(vec![Draft { name: suggest_name(&d), def: d, scope: None, kind: "JSON definition" }]);
    }
    let servers = obj.get("mcpServers").or_else(|| obj.get("servers")).and_then(Value::as_object).unwrap_or(obj);
    let mut out = Vec::new();
    for (name, def) in servers {
        if !looks_def(def) {
            return Err(format!("`{name}` is not a server definition (no command, url or type)"));
        }
        out.push(Draft { name: name.clone(), def: McpDef { value: def.clone() }, scope: None, kind: "JSON" });
    }
    if out.is_empty() {
        return Err("no server in the JSON".into());
    }
    Ok(out)
}

/// A valid server name for the CLIs (letters, digits, `-`, `_`, `.`; at most 64).
pub fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && !n.starts_with('-') && n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

// ----------------------------------------------------------------- .mcp.json text edits

/// Byte range of the JSON value starting at `i` (string-aware bracket matching).
fn value_end(s: &[u8], mut i: usize) -> Option<usize> {
    while i < s.len() && s[i].is_ascii_whitespace() {
        i += 1;
    }
    match s.get(i)? {
        b'{' | b'[' => {
            let mut depth = 0i32;
            let mut in_str = false;
            while i < s.len() {
                let c = s[i];
                if in_str {
                    if c == b'\\' {
                        i += 1;
                    } else if c == b'"' {
                        in_str = false;
                    }
                } else if c == b'"' {
                    in_str = true;
                } else if c == b'{' || c == b'[' {
                    depth += 1;
                } else if c == b'}' || c == b']' {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                i += 1;
            }
            None
        }
        b'"' => {
            i += 1;
            while i < s.len() {
                if s[i] == b'\\' {
                    i += 1;
                } else if s[i] == b'"' {
                    return Some(i + 1);
                }
                i += 1;
            }
            None
        }
        _ => {
            while i < s.len() && !b",}]\n".contains(&s[i]) {
                i += 1;
            }
            Some(i)
        }
    }
}

/// (key start, value end) of the member `key` of the object starting at `obj` (`{`).
pub fn member_span(text: &str, obj: usize, key: &str) -> Option<(usize, usize)> {
    member_value(text, obj, key)
}

/// Offset of the value of top-level key `key` in the object starting at `obj` (`{`).
fn member_value(text: &str, obj: usize, key: &str) -> Option<(usize, usize)> {
    let s = text.as_bytes();
    let mut i = obj + 1;
    loop {
        while i < s.len() && (s[i].is_ascii_whitespace() || s[i] == b',') {
            i += 1;
        }
        if s.get(i)? == &b'}' {
            return None;
        }
        let kend = value_end(s, i)?;
        let k: String = serde_json::from_str(&text[i..kend]).ok()?;
        let mut j = kend;
        while j < s.len() && s[j] != b':' {
            j += 1;
        }
        let vstart = j + 1;
        let vend = value_end(s, vstart)?;
        if k == key {
            return Some((i, vend));
        }
        i = vend;
    }
}

fn indent_json(v: &Value, indent: &str) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default().lines().enumerate().map(|(n, l)| if n == 0 { l.to_string() } else { format!("{indent}{l}") }).collect::<Vec<_>>().join("\n")
}

/// `.mcp.json` text with server `name` added (or replaced), every other byte kept.
pub fn mcp_json_with(text: Option<&str>, name: &str, def: &Value) -> Result<String, String> {
    let entry = |indent: &str| format!("{}: {}", serde_json::to_string(name).unwrap_or_default(), indent_json(def, indent));
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return Ok(format!("{{\n  \"mcpServers\": {{\n    {}\n  }}\n}}\n", entry("    ")));
    };
    let v: Value = serde_json::from_str(text).map_err(|e| format!(".mcp.json is not valid JSON ({e}); fix it first"))?;
    if !v.is_object() {
        return Err(".mcp.json is not a JSON object".into());
    }
    let s = text.as_bytes();
    let obj = text.find('{').ok_or(".mcp.json has no object")?;
    let Some((_, vend)) = member_value(text, obj, "mcpServers") else {
        // add the member at the top of the object
        let rest = &text[obj + 1..];
        let empty = rest.trim_start().starts_with('}');
        return Ok(format!("{}\n  \"mcpServers\": {{\n    {}\n  }}{}{}", &text[..=obj], entry("    "), if empty { "\n" } else { "," }, if empty { rest.trim_start() } else { rest }));
    };
    let vstart = {
        let mut j = vend - 1;
        // find the matching `{` of this value
        let mut depth = 0;
        loop {
            match s[j] {
                b'}' => depth += 1,
                b'{' => {
                    depth -= 1;
                    if depth == 0 {
                        break j;
                    }
                }
                _ => {}
            }
            if j == 0 {
                return Err("cannot find mcpServers".into());
            }
            j -= 1;
        }
    };
    if v["mcpServers"].get(name).is_some() {
        let (ks, ke) = member_value(text, vstart, name).ok_or("cannot find the server")?;
        let line_start = text[..ks].rfind('\n').map(|p| p + 1).unwrap_or(0);
        let indent: String = text[line_start..ks].chars().take_while(|c| c.is_whitespace()).collect();
        return Ok(format!("{}{}{}", &text[..ks], entry(&indent), &text[ke..]));
    }
    let inner = &text[vstart + 1..vend - 1];
    if inner.trim().is_empty() {
        return Ok(format!("{}{{\n    {}\n  }}{}", &text[..vstart], entry("    "), &text[vend..]));
    }
    // after the last member, same indentation as the first one
    let first = vstart + 1 + inner.find(|c: char| !c.is_whitespace()).unwrap_or(0);
    let line_start = text[..first].rfind('\n').map(|p| p + 1).unwrap_or(0);
    let indent: String = text[line_start..first].chars().take_while(|c| c.is_whitespace()).collect();
    let last_end = vstart + 1 + inner.trim_end().len();
    Ok(format!("{},\n{indent}{}{}", &text[..last_end], entry(&indent), &text[last_end..]))
}

/// `.mcp.json` text without server `name`.
pub fn mcp_json_without(text: &str, name: &str) -> Result<String, String> {
    let obj = text.find('{').ok_or(".mcp.json has no object")?;
    let (_, vend) = member_value(text, obj, "mcpServers").ok_or("no mcpServers")?;
    let s = text.as_bytes();
    let mut vstart = vend - 1;
    let mut depth = 0;
    loop {
        match s[vstart] {
            b'}' => depth += 1,
            b'{' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        vstart -= 1;
    }
    let (ks, ke) = member_value(text, vstart, name).ok_or_else(|| format!("no server `{name}` in .mcp.json"))?;
    // remove the member and one adjacent comma (the following one, else the preceding one)
    let after = &text[ke..];
    let t = after.trim_start();
    let (cut_start, cut_end) = if let Some(rest) = t.strip_prefix(',') {
        let skip = after.len() - rest.len();
        let ws = rest.len() - rest.trim_start().len();
        (ks, ke + skip + ws)
    } else {
        let before = text[..ks].trim_end();
        match before.strip_suffix(',') {
            Some(b) => (b.len(), ke),
            None => (ks, ke),
        }
    };
    let out = format!("{}{}", &text[..cut_start], &text[cut_end..]);
    serde_json::from_str::<Value>(&out).map_err(|e| format!("could not remove it cleanly ({e})"))?;
    Ok(out)
}

// --------------------------------------------------------------------- CLI arguments

/// Arguments of `claude mcp add-json <name> - --scope <s>` (the JSON goes on stdin, never on
/// the command line where other processes could read it).
pub fn claude_add_json_args(name: &str, scope: Scope) -> Vec<String> {
    vec!["mcp".into(), "add-json".into(), name.into(), "-".into(), "--scope".into(), scope.id().into()]
}

pub fn claude_remove_args(name: &str, scope: Scope) -> Vec<String> {
    vec!["mcp".into(), "remove".into(), name.into(), "--scope".into(), scope.id().into()]
}

/// `codex mcp add <name> [--env K=V]... -- <command> <args>` / `--url <url>`.
pub fn codex_add_args(name: &str, def: &McpDef) -> Result<Vec<String>, String> {
    let mut a = vec!["mcp".to_string(), "add".into(), name.into()];
    if def.is_stdio() {
        for (k, v) in def.env() {
            a.push("--env".into());
            a.push(format!("{k}={v}"));
        }
        a.push("--".into());
        a.push(def.command().ok_or("no command")?.to_string());
        a.extend(def.args());
    } else if def.transport() == "http" {
        a.push("--url".into());
        a.push(def.url().ok_or("no url")?.to_string());
    } else {
        return Err(format!("Codex takes stdio and streamable HTTP servers, not {}", def.transport()));
    }
    Ok(a)
}

pub fn codex_remove_args(name: &str) -> Vec<String> {
    vec!["mcp".into(), "remove".into(), name.into()]
}

/// The item that `key` names among `items` (helper for the app).
pub fn item_of<'a>(items: &'a [Item], key: &str) -> Option<&'a Item> {
    items.iter().find(|i| i.key() == key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_kinds() {
        let d = &parse_paste("npx -y @modelcontextprotocol/server-github").unwrap()[0];
        assert_eq!(d.name, "github");
        assert_eq!(d.def.command(), Some("npx"));
        assert_eq!(d.def.args(), vec!["-y", "@modelcontextprotocol/server-github"]);
        let d = &parse_paste("GITHUB_TOKEN=ghp_x npx -y @modelcontextprotocol/server-github").unwrap()[0];
        assert_eq!(d.def.env(), vec![("GITHUB_TOKEN".to_string(), "ghp_x".to_string())]);
        let d = &parse_paste("uvx mcp-server-fetch").unwrap()[0];
        assert_eq!(d.name, "fetch");
        let d = &parse_paste("docker run -i --rm -e TOKEN ghcr.io/github/github-mcp-server").unwrap()[0];
        assert_eq!(d.name, "github");
        let d = &parse_paste("https://mcp.sentry.dev/mcp").unwrap()[0];
        assert_eq!((d.name.as_str(), d.def.transport(), d.def.url()), ("sentry", "http", Some("https://mcp.sentry.dev/mcp")));
        assert_eq!(parse_paste("https://x.example.com/sse").unwrap()[0].def.transport(), "sse");
        let d = &parse_paste("claude mcp add my-server -s user -e API_KEY=xxx -e B=2 -- node ./my-server.js --flag").unwrap()[0];
        assert_eq!((d.name.as_str(), d.scope), ("my-server", Some(Scope::User)));
        assert_eq!(d.def.command(), Some("node"));
        assert_eq!(d.def.args(), vec!["./my-server.js", "--flag"]);
        assert_eq!(d.def.env().len(), 2);
        let d = &parse_paste("claude mcp add --transport http sentry https://mcp.sentry.dev/mcp --header \"Authorization: Bearer abc\"").unwrap()[0];
        assert_eq!(d.def.transport(), "http");
        assert_eq!(d.def.headers(), vec![("Authorization".to_string(), "Bearer abc".to_string())]);
        let d = &parse_paste(r#"claude mcp add-json weather '{"type":"stdio","command":"/opt/w","args":[]}' --scope project"#).unwrap()[0];
        assert_eq!((d.name.as_str(), d.scope, d.def.command()), ("weather", Some(Scope::Project), Some("/opt/w")));
        let d = &parse_paste("codex mcp add docs --env A=1 -- npx -y docs-mcp").unwrap()[0];
        assert_eq!((d.name.as_str(), d.def.command()), ("docs", Some("npx")));
        let v = parse_paste(r#"{"mcpServers":{"a":{"command":"x"},"b":{"type":"http","url":"https://b"}}}"#).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(parse_paste(r#"{"servers":{"a":{"command":"x"}}}"#).unwrap()[0].name, "a");
        assert_eq!(parse_paste(r#"{"command":"npx","args":["-y","@x/server-memory"]}"#).unwrap()[0].name, "memory");
        assert!(parse_paste("{bad").is_err());
        assert!(parse_paste("echo 'unterminated").is_err());
    }

    #[test]
    fn secrets_are_found_masked_and_turned_into_references() {
        assert!(is_secret("GITHUB_TOKEN", "x"));
        assert!(is_secret("API_KEY", "x"));
        assert!(is_secret("DB_PASSWORD", "x"));
        assert!(!is_secret("LOG_LEVEL", "debug"));
        assert!(!is_secret("PATH", "/usr/bin"));
        assert!(is_secret("X", "sk-ant-api03-AbCdEfGh1234567890xyzQ"));
        assert!(!is_secret("URL", "https://example.com/a/very/long/path/abc"));
        let d = McpDef { value: json!({"command":"x","env":{"GITHUB_TOKEN":"ghp_123","LEVEL":"info","K":"${K}"},"headers":{"Authorization":"Bearer abc"}}) };
        let s = d.literal_secrets();
        assert_eq!(s.len(), 2, "{s:?}");
        assert_eq!(d.masked()["env"]["GITHUB_TOKEN"], MASK);
        assert_eq!(d.masked()["env"]["LEVEL"], "info");
        let (r, taken) = d.with_references("gh");
        assert_eq!(r.value["env"]["GITHUB_TOKEN"], "${GITHUB_TOKEN}");
        assert_eq!(r.value["headers"]["Authorization"], "Bearer ${GH_AUTHORIZATION}");
        assert!(taken.contains(&("GITHUB_TOKEN".to_string(), "ghp_123".to_string())));
        assert!(taken.contains(&("GH_AUTHORIZATION".to_string(), "abc".to_string())));
        assert!(r.literal_secrets().is_empty());
    }

    #[test]
    fn mcp_json_edits_keep_the_rest() {
        let t = "{\n  \"other\": 1,\n  \"mcpServers\": {\n    \"a\": {\"command\": \"x\"}\n  }\n}\n";
        let n = mcp_json_with(Some(t), "b", &json!({"command": "y"})).unwrap();
        let v: Value = serde_json::from_str(&n).unwrap();
        assert_eq!(v["mcpServers"]["b"]["command"], "y");
        assert_eq!(v["mcpServers"]["a"]["command"], "x");
        assert!(n.starts_with("{\n  \"other\": 1,\n  \"mcpServers\": {\n    \"a\": {\"command\": \"x\"},\n    \"b\": {"), "{n}");
        let r = mcp_json_without(&n, "a").unwrap();
        let v: Value = serde_json::from_str(&r).unwrap();
        assert!(v["mcpServers"].get("a").is_none() && v["mcpServers"]["b"].is_object());
        let r2 = mcp_json_without(&r, "b").unwrap();
        assert_eq!(serde_json::from_str::<Value>(&r2).unwrap()["mcpServers"], json!({}));
        let fresh = mcp_json_with(None, "a", &json!({"command": "x"})).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&fresh).unwrap()["mcpServers"]["a"]["command"], "x");
        let no_member = mcp_json_with(Some("{\"x\": 1}"), "a", &json!({"command": "x"})).unwrap();
        let v: Value = serde_json::from_str(&no_member).unwrap();
        assert_eq!((v["x"].clone(), v["mcpServers"]["a"]["command"].clone()), (json!(1), json!("x")));
        let replaced = mcp_json_with(Some(t), "a", &json!({"command": "z"})).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&replaced).unwrap()["mcpServers"]["a"]["command"], "z");
        assert!(mcp_json_with(Some("{bad"), "a", &json!({})).is_err());
    }

    #[test]
    fn hash_is_bound_to_the_definition() {
        let a = McpDef { value: json!({"command":"x","args":["1"]}) };
        let b = McpDef { value: json!({"args":["1"],"command":"x"}) };
        let c = McpDef { value: json!({"command":"x","args":["2"]}) };
        assert_eq!(a.hash(), b.hash());
        assert_ne!(a.hash(), c.hash());
        assert!(McpDef { value: json!({"url":"https://x"}) }.problem().unwrap().contains("no \"type\""));
        assert_eq!(codex_add_args("d", &a).unwrap(), vec!["mcp", "add", "d", "--", "x", "1"]);
    }
}

//! The user's OpenSSH client configuration, read for the "Connect to Host..." list and
//! appended to by "+ Add New SSH Host..." (never anything else: Ferrum never reads keys,
//! known hosts or passwords; `ssh` itself applies the configuration when it connects).
//!
//! Reading follows `ssh_config(5)` closely enough for a host list: `Keyword args` or
//! `Keyword=args`, keywords case-insensitive, double-quoted arguments, full-line `#`
//! comments. `Host` lines name entries; patterns with `*` / `?` and negations (`!x`) are not
//! hosts and are skipped, as are names Ferrum would refuse to pass to `ssh`. `HostName`,
//! `User` and `Port` of a block describe its entries (first value wins, as in ssh).
//! `Include` (relative paths are under `~/.ssh`, `~/` expanded, `*` / `?` in the file name)
//! is followed to a depth of [`MAX_DEPTH`], at most [`MAX_FILES`] files of at most
//! [`MAX_FILE_BYTES`] each. `Match` blocks are skipped.

use crate::launcher::valid_ssh_destination;
use std::path::{Path, PathBuf};

pub const MAX_DEPTH: usize = 8;
pub const MAX_FILES: usize = 64;
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SshHost {
    pub alias: String,
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<String>,
    /// The file that names it.
    pub source: PathBuf,
}

impl SshHost {
    /// `me@box.example.com:2222` (what the pick shows beside the alias).
    pub fn describe(&self) -> String {
        let mut s = String::new();
        if let Some(u) = &self.user {
            s.push_str(u);
            s.push('@');
        }
        s.push_str(self.hostname.as_deref().unwrap_or(&self.alias));
        if let Some(p) = &self.port {
            s.push(':');
            s.push_str(p);
        }
        s
    }
}

/// The user's config file: `~/.ssh/config` (`home`: `$HOME` / `%USERPROFILE%`).
pub fn user_config(home: &Path) -> PathBuf {
    home.join(".ssh").join("config")
}

/// The user's home directory (`HOME`, on Windows `USERPROFILE`).
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// Split one line into keyword + arguments (`None`: blank / comment).
pub fn tokenize(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
    let keyword = line[..end].to_ascii_lowercase();
    let mut rest = line[end..].trim_start();
    if let Some(r) = rest.strip_prefix('=') {
        rest = r.trim_start();
    }
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    let mut have = false;
    for c in rest.chars() {
        match c {
            '"' => {
                in_q = !in_q;
                have = true;
            }
            c if c.is_whitespace() && !in_q => {
                if have {
                    args.push(std::mem::take(&mut cur));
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
        args.push(cur);
    }
    Some((keyword, args))
}

struct Reader<'a> {
    ssh_dir: PathBuf,
    home: PathBuf,
    read: &'a dyn Fn(&Path) -> Option<String>,
    list: &'a dyn Fn(&Path) -> Vec<PathBuf>,
    files: usize,
    out: Vec<SshHost>,
}

fn glob_match(pat: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pat.chars().collect(), name.chars().collect());
    fn m(p: &[char], n: &[char]) -> bool {
        match (p.first(), n.first()) {
            (None, None) => true,
            (Some('*'), _) => m(&p[1..], n) || (!n.is_empty() && m(p, &n[1..])),
            (Some('?'), Some(_)) => m(&p[1..], &n[1..]),
            (Some(a), Some(b)) if a == b => m(&p[1..], &n[1..]),
            _ => false,
        }
    }
    m(&p, &n)
}

impl Reader<'_> {
    fn include(&mut self, arg: &str) -> Vec<PathBuf> {
        let p = if let Some(r) = arg.strip_prefix("~/") {
            self.home.join(r)
        } else if Path::new(arg).is_absolute() {
            PathBuf::from(arg)
        } else {
            self.ssh_dir.join(arg)
        };
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if !name.contains(['*', '?']) {
            return vec![p];
        }
        let Some(dir) = p.parent() else { return Vec::new() };
        let mut v: Vec<PathBuf> = (self.list)(dir).into_iter().filter(|f| f.file_name().is_some_and(|n| glob_match(&name, &n.to_string_lossy()))).collect();
        v.sort();
        v
    }

    fn file(&mut self, path: &Path, depth: usize) {
        if depth > MAX_DEPTH || self.files >= MAX_FILES {
            return;
        }
        self.files += 1;
        let Some(text) = (self.read)(path) else { return };
        // Entries of the block being read (indices into `out`); `None`: a Match block.
        let mut block: Option<Vec<usize>> = Some(Vec::new());
        for line in text.lines() {
            let Some((kw, args)) = tokenize(line) else { continue };
            match kw.as_str() {
                "host" => {
                    let mut idx = Vec::new();
                    for a in &args {
                        if a.contains(['*', '?']) || a.starts_with('!') || !valid_ssh_destination(a) || a.contains('@') {
                            continue;
                        }
                        if let Some(i) = self.out.iter().position(|h| h.alias == *a) {
                            idx.push(i); // a later block adds to an earlier entry (first value wins)
                        } else {
                            self.out.push(SshHost { alias: a.clone(), source: path.to_path_buf(), ..Default::default() });
                            idx.push(self.out.len() - 1);
                        }
                    }
                    block = Some(idx);
                }
                "match" => block = None,
                "include" => {
                    for a in &args {
                        for f in self.include(a) {
                            self.file(&f, depth + 1);
                        }
                    }
                }
                "hostname" | "user" | "port" => {
                    let (Some(b), Some(v)) = (&block, args.first()) else { continue };
                    for &i in b {
                        let h = &mut self.out[i];
                        let slot = match kw.as_str() {
                            "hostname" => &mut h.hostname,
                            "user" => &mut h.user,
                            _ => &mut h.port,
                        };
                        if slot.is_none() {
                            *slot = Some(v.clone());
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Hosts of the config at `config` with injectable file access (tests): `read` returns a
/// file's text (`None`: missing / unreadable / too large), `list` a directory's entries.
pub fn hosts_with(config: &Path, home: &Path, read: &dyn Fn(&Path) -> Option<String>, list: &dyn Fn(&Path) -> Vec<PathBuf>) -> Vec<SshHost> {
    let ssh_dir = config.parent().map(Path::to_path_buf).unwrap_or_else(|| home.join(".ssh"));
    let mut r = Reader { ssh_dir, home: home.to_path_buf(), read, list, files: 0, out: Vec::new() };
    r.file(config, 0);
    r.out
}

/// Hosts of the user's `~/.ssh/config` (and its includes) on this machine. Reads files;
/// call it off the UI thread.
pub fn user_hosts(home: &Path) -> Vec<SshHost> {
    let read = |p: &Path| -> Option<String> {
        let m = std::fs::metadata(p).ok()?;
        if !m.is_file() || m.len() > MAX_FILE_BYTES {
            return None;
        }
        std::fs::read_to_string(p).ok()
    };
    let list = |d: &Path| -> Vec<PathBuf> { std::fs::read_dir(d).map(|rd| rd.flatten().map(|e| e.path()).take(1000).collect()).unwrap_or_default() };
    hosts_with(&user_config(home), home, &read, &list)
}

/// A host the user typed for "+ Add New SSH Host..." (`ssh [-p port] [-l user] [-i file]
/// [user@]host`, as VS Code accepts it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewHost {
    pub alias: String,
    pub hostname: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity: Option<String>,
}

/// Parse "Enter SSH Connection Command". Only `-p`, `-l`, `-i` are accepted; everything is
/// validated (no option injection: the result is written as data into the config file).
pub fn parse_ssh_command(input: &str) -> Result<NewHost, String> {
    let mut words: Vec<String> = Vec::new();
    // Reuse the config tokenizer for the quoting rules (keyword = first word).
    let Some((first, rest)) = tokenize(&format!("x {}", input.trim())) else { return Err("type a host, e.g. ssh me@build-box".into()) };
    debug_assert_eq!(first, "x");
    words.extend(rest);
    if words.first().is_some_and(|w| w == "ssh" || w == "ssh.exe") {
        words.remove(0);
    }
    let (mut user, mut port, mut identity, mut dest) = (None, None, None, None);
    let mut it = words.into_iter();
    while let Some(w) = it.next() {
        match w.as_str() {
            "-p" => port = Some(it.next().ok_or("-p needs a port")?),
            "-l" => user = Some(it.next().ok_or("-l needs a user name")?),
            "-i" => identity = Some(it.next().ok_or("-i needs a key file")?),
            w if w.starts_with('-') => return Err(format!("the option {w} is not supported here; edit the SSH configuration file for it")),
            _ if dest.is_some() => return Err("only one host, and no remote command".into()),
            _ => dest = Some(w),
        }
    }
    let dest = dest.ok_or("no host given")?;
    let (u, host) = match dest.split_once('@') {
        Some((u, h)) => (Some(u.to_string()), h.to_string()),
        None => (None, dest.clone()),
    };
    let user = user.or(u);
    if !valid_ssh_destination(&host) || host.contains('@') {
        return Err(format!("'{host}' is not a host name Ferrum accepts (letters, digits, '.', '_', '-')"));
    }
    if let Some(u) = &user
        && !valid_ssh_destination(u)
    {
        return Err(format!("'{u}' is not a user name Ferrum accepts"));
    }
    let port = match port {
        None => None,
        Some(p) => Some(p.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(|| format!("'{p}' is not a port"))?),
    };
    if let Some(i) = &identity
        && (i.is_empty() || i.contains(['\n', '\r', '"', '\0']))
    {
        return Err("the key file name cannot contain quotes or line breaks".into());
    }
    Ok(NewHost { alias: host.clone(), hostname: host, user, port, identity })
}

/// The lines "+ Add New SSH Host..." shows and then appends.
pub fn host_block(h: &NewHost) -> String {
    let mut s = format!("Host {}\n  HostName {}\n", h.alias, h.hostname);
    if let Some(u) = &h.user {
        s.push_str(&format!("  User {u}\n"));
    }
    if let Some(p) = h.port {
        s.push_str(&format!("  Port {p}\n"));
    }
    if let Some(i) = &h.identity {
        if i.contains(char::is_whitespace) {
            s.push_str(&format!("  IdentityFile \"{i}\"\n"));
        } else {
            s.push_str(&format!("  IdentityFile {i}\n"));
        }
    }
    s
}

/// Append `block` to `config` (creating `~/.ssh` owner-only and the file mode 0600 if
/// missing), separated from what is there by a blank line.
pub fn append_block(config: &Path, block: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = config.parent()
        && !dir.exists()
    {
        ferrum_platform::private::ensure_private_dir(dir)?;
    }
    let existing = std::fs::read(config).unwrap_or_default();
    let mut f = if config.exists() {
        std::fs::OpenOptions::new().append(true).open(config)?
    } else {
        ferrum_platform::private::create_new_private(config)?
    };
    let mut text = String::new();
    if !existing.is_empty() {
        if !existing.ends_with(b"\n") {
            text.push('\n');
        }
        text.push('\n');
    }
    text.push_str(block);
    f.write_all(text.as_bytes())?;
    f.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn fake(files: &[(&str, &str)]) -> (HashMap<PathBuf, String>, Vec<PathBuf>) {
        let m: HashMap<PathBuf, String> = files.iter().map(|(p, t)| (PathBuf::from(p), t.to_string())).collect();
        let all = m.keys().cloned().collect();
        (m, all)
    }

    fn hosts(files: &[(&str, &str)]) -> Vec<SshHost> {
        let (m, all) = fake(files);
        let read = |p: &Path| m.get(p).cloned();
        let list = |d: &Path| all.iter().filter(|f| f.parent() == Some(d)).cloned().collect::<Vec<_>>();
        hosts_with(Path::new("/h/.ssh/config"), Path::new("/h"), &read, &list)
    }

    #[test]
    fn tokenizer() {
        assert_eq!(tokenize("  Host a b  "), Some(("host".into(), vec!["a".into(), "b".into()])));
        assert_eq!(tokenize("HostName=box.example"), Some(("hostname".into(), vec!["box.example".into()])));
        assert_eq!(tokenize("User = me"), Some(("user".into(), vec!["me".into()])));
        assert_eq!(tokenize(r#"IdentityFile "~/my keys/id""#), Some(("identityfile".into(), vec!["~/my keys/id".into()])));
        assert_eq!(tokenize("# Host x"), None);
        assert_eq!(tokenize("   "), None);
    }

    #[test]
    fn hosts_patterns_quoting_and_blocks() {
        let h = hosts(&[(
            "/h/.ssh/config",
            "# mine\nHost build-box  \"quoted\"  *.corp  !nope web?  -oProxyCommand=x  bad;name\n  HostName 10.0.0.5\n  User me\n  Port 2222\n\nHost *\n  User everyone\n\nhost=Second\n  hostname=second.example\nMatch host foo\n  User matched\nHost build-box\n  User later\n",
        )]);
        let names: Vec<&str> = h.iter().map(|x| x.alias.as_str()).collect();
        assert_eq!(names, ["build-box", "quoted", "Second"]);
        assert_eq!(h[0].describe(), "me@10.0.0.5:2222", "first value wins");
        assert_eq!(h[2].hostname.as_deref(), Some("second.example"));
        assert_eq!(h[2].user, None, "Host * is not an entry and Match is skipped");
    }

    #[test]
    fn includes_are_followed_and_bounded() {
        let h = hosts(&[
            ("/h/.ssh/config", "Include config.d/*\nInclude ~/other.conf /abs/x.conf\nHost top\n"),
            ("/h/.ssh/config.d/10-work", "Host work1 work2\n  HostName w.example\n"),
            ("/h/.ssh/config.d/20-home", "Host pi\nInclude loop\n"),
            ("/h/.ssh/loop", "Host looped\nInclude loop\n"),
            ("/h/other.conf", "Host other\n"),
            ("/abs/x.conf", "Host abs\n"),
        ]);
        let names: Vec<&str> = h.iter().map(|x| x.alias.as_str()).collect();
        assert_eq!(names, ["work1", "work2", "pi", "looped", "other", "abs", "top"]);
        assert_eq!(h[1].hostname.as_deref(), Some("w.example"));
        assert_eq!(h[0].source, PathBuf::from("/h/.ssh/config.d/10-work"));
        // A self-include stops at the file / depth bounds instead of looping.
        let h = hosts(&[("/h/.ssh/config", "Host a\nInclude config\n")]);
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn missing_config_is_empty() {
        assert!(hosts(&[]).is_empty());
    }

    #[test]
    fn add_host_command() {
        let h = parse_ssh_command("ssh -p 2222 me@box.example").unwrap();
        assert_eq!(h, NewHost { alias: "box.example".into(), hostname: "box.example".into(), user: Some("me".into()), port: Some(2222), identity: None });
        assert_eq!(host_block(&h), "Host box.example\n  HostName box.example\n  User me\n  Port 2222\n");
        let h = parse_ssh_command(r#"box -l me -i "~/.ssh/my key""#).unwrap();
        assert_eq!(host_block(&h), "Host box\n  HostName box\n  User me\n  IdentityFile \"~/.ssh/my key\"\n");
        for bad in ["", "ssh", "ssh -oProxyCommand=x box", "ssh -- -oProxyCommand=x", "ssh box ls", "ssh -p 0 box", "ssh -p x box", "ssh 'a;b'", "ssh -l '-x' box", "ssh a@b@c"] {
            assert!(parse_ssh_command(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn append_creates_private_file_and_separates_blocks() {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join(".ssh").join("config");
        append_block(&cfg, "Host a\n  HostName a\n").unwrap();
        append_block(&cfg, "Host b\n  HostName b\n").unwrap();
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "Host a\n  HostName a\n\nHost b\n  HostName b\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(cfg.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let names: Vec<String> = user_hosts(d.path()).into_iter().map(|h| h.alias).collect();
        assert_eq!(names, ["a", "b"]);
    }
}

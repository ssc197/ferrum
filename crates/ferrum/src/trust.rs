//! Workspace trust: one service every feature consults.
//!
//! **The decision function** is [`decide`]: "may code from this location be run, or its
//! settings honoured?" for any file or folder path. Every consumer asks it — the language
//! server spawn (for the document's folder AND the server root), the workspace settings
//! layer, Git hooks / repository filters (both for the open folder), the command check of
//! language-server programs, the containment check of server edits — so trust is a
//! property of a location, not of the window. Rules:
//! 1. An OPENED folder is trusted only by a record for exactly that folder
//!    ([`decide_open_folder`]); a trusted parent does not trust a folder later created
//!    under it. Every path inside the open folder is decided under that rule first
//!    ([`decide`] applies it centrally): while the open folder is not trusted by its own
//!    record, nothing inside it is.
//! 2. Loose files (no folder open, or outside the open folder) are decided by the nearest
//!    recorded ancestor folder. A folder recorded untrusted inside a trusted one is
//!    untrusted.
//! 3. A record carries the folder's identity: device + inode + creation (birth) time where
//!    the filesystem reports it (statx `btime`; Windows: volume serial number + file id +
//!    creation time, `ferrum_platform::fsid`). If the folder now at that path has a
//!    different identity (it was replaced), or a `trusted` record has no identity (older
//!    file format), the location is *undecided*.
//! 4. Undecided counts as untrusted for running code; only an open folder that is
//!    undecided gets the trust prompt.
//! 5. `/`, `$HOME`, any folder with fewer than 3 path components, system folders and the
//!    user's config / cache / data folders (and their ancestors) can never be trusted: such
//!    records are refused by [`record_to`] and ignored by [`decide`] ([`trust_refusal`]).
//!    Windows ([`windows_broad_root`]): drive and share roots and their direct children,
//!    `X:\Users` and every `X:\Users\<name>`, `%SystemRoot%`, `Program Files*`,
//!    `%ProgramData%`, `$Recycle.Bin` / `System Volume Information` / `Recovery` on any
//!    drive, device paths, and inside a WSL share (`\\wsl$\<distro>`,
//!    `\\wsl.localhost\<distro>`) the Linux rules for the path inside the distribution.
//!    Paths compare case-insensitively there, after `canonicalize` (junctions, symbolic
//!    links and 8.3 short names resolved, the `\\?\` prefix dropped).
//! 6. A language-server root that CONTAINS a folder recorded untrusted is refused
//!    ([`untrusted_inside`]).
//!
//! Decisions persist in `<config dir>/workspace-trust.json` as
//! `{ "trusted": [{ "path", "dev", "ino", "btime" }], "untrusted": [...] }` (plain path
//! strings are still read: as untrusted they apply, as trusted they are undecided; records
//! without `btime` match on device + inode). `Workspaces: Manage Trusted Folders` lists
//! and removes them.
//!
//! While the open folder is untrusted (Restricted Mode): no language server is spawned for
//! it; the settings accessor ignores workspace values for [`is_restricted_key`] key paths
//! (see `Settings::set_workspace_restriction`); Git hooks / repository filters are off;
//! `workspace/configuration` never contains its workspace layer (`lsp::config`).
//!
//! Hooks: [`decide`], [`Workbench::is_trusted`], [`Workbench::set_workspace_trust`],
//! [`Workbench::prompt_trust_if_undecided`], [`load_settings`], [`decorate_status`].

use crate::modal::Modal;
use crate::notify::Level;
use crate::statusbar::StatusItem;
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use ferrum_workspace::Settings;
use ferrum_workspace::safe_read::{ReadPolicy, read_optional};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Trust state of the open folder (a cache of [`decide_open_folder`] for the root).
#[derive(Clone, Debug, Default)]
pub struct TrustState {
    pub root: Option<crate::host::HostPath>,
    pub trusted: bool,
    /// A decision is recorded for `root` (no prompt needed).
    pub decided: bool,
    /// `root` is a scratch folder of Agent Mode (`agent_mode::scratch::is_scratch`, computed
    /// from the path when the folder opens, never recorded): `trusted` is false, `decided`
    /// true, and agents may run ([`Workbench::agents_trusted`]).
    pub scratch: bool,
}

impl TrustState {
    /// The trust state of a local folder just opened: a scratch folder is never trusted and
    /// never prompts; any other folder by its recorded decision ([`decide_open_folder`]).
    pub fn of_local_folder(root: &Path) -> TrustState {
        let host = Some(crate::host::HostPath::Local(root.to_path_buf()));
        if crate::agent_mode::scratch::is_scratch(root) {
            return TrustState { root: host, trusted: false, decided: true, scratch: true };
        }
        let d = decide_open_folder(root);
        TrustState { root: host, trusted: d == Decision::Trusted, decided: d != Decision::Undecided, scratch: false }
    }
}

/// What trust and Manage Workspace Trust answer in a scratch folder.
pub const SCRATCH_REFUSAL: &str = "A scratch folder cannot be trusted. Move the files to a project folder to use workspace features.";

/// Outcome of [`decide`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Trusted,
    Untrusted,
    /// No (valid) record: treated as untrusted; an open folder gets the prompt.
    Undecided,
}

/// The identity of a folder: what a record must still match. Device + inode survive
/// renames of other things and normal use; the birth time (where the filesystem reports
/// it) changes when the folder is deleted and recreated even if the inode number is reused
/// (`rm -rf proj && git clone evil proj`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub dev: u64,
    pub ino: u64,
    /// Birth time in nanoseconds since the epoch (`None`: not reported by the filesystem).
    pub btime: Option<u128>,
}

impl Identity {
    /// Does the folder's identity `now` match this recorded one? A record without a birth
    /// time (older format, or a filesystem without one) matches on device + inode.
    ///
    /// This is the rule for `untrusted` records (a missing birth time is lenient: the folder
    /// stays untrusted). A TRUSTED record uses [`Identity::matches_trusted`].
    fn matches(&self, now: &Identity) -> bool {
        self.dev == now.dev && self.ino == now.ino && (self.btime.is_none() || self.btime == now.btime)
    }

    /// Does a TRUSTED record with this identity still describe the folder `now`? A record
    /// without a birth time matches on device + inode only while the filesystem still
    /// reports none for the folder; once it reports one the record cannot prove the folder
    /// is the same one (inode reuse after `rm -rf proj && git clone evil proj`), so the
    /// decision is undecided and the user is asked once (the new record stores the birth time).
    fn matches_trusted(&self, now: &Identity) -> bool {
        self.dev == now.dev && self.ino == now.ino && (self.btime == now.btime || (self.btime.is_none() && now.btime.is_none()))
    }
}

/// One recorded decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub path: String,
    pub id: Option<Identity>,
}

fn file() -> PathBuf {
    ferrum_workspace::settings::config_dir().join("workspace-trust.json")
}

fn canonical(p: &Path) -> PathBuf {
    use ferrum_platform::paths::canonicalize;
    if let Ok(c) = canonicalize(p) {
        return c;
    }
    // A path that does not exist (yet): its nearest existing ancestor, canonicalized.
    let mut rest = Vec::new();
    let mut cur = p.to_path_buf();
    while let Some(name) = cur.file_name().map(|n| n.to_os_string()) {
        if !cur.pop() {
            break;
        }
        rest.push(name);
        if let Ok(c) = canonicalize(&cur) {
            let mut out = c;
            for r in rest.iter().rev() {
                out.push(r);
            }
            return out;
        }
    }
    p.to_path_buf()
}

/// Directory identity (device, inode) of `dir`.
pub fn identity(dir: &Path) -> Option<(u64, u64)> {
    identity_full(dir).map(|i| (i.dev, i.ino))
}

/// Full directory identity of `dir` (device, inode, birth time).
pub fn identity_full(dir: &Path) -> Option<Identity> {
    let m = std::fs::metadata(dir).ok().filter(|m| m.is_dir())?;
    // `created()` is statx(STATX_BTIME) on Linux: an error where the filesystem has none.
    let btime = m.created().ok().filter(|_| birth_time_usable(dir)).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos());
    // Unix: st_dev / st_ino. Windows: volume serial number / file id.
    let id = ferrum_platform::fsid::path_id(dir).ok()?;
    Some(Identity { dev: id.dev, ino: id.ino, btime })
}

/// Is the "creation time" the file system reports for `dir` a birth time? Not inside a WSL
/// share (`\\wsl.localhost\<distro>`, `\\wsl$\<distro>`, a drive mapped to one): Windows
/// reports the Linux directory's change time there, which moves whenever an entry of the
/// folder is added or removed. The record then matches on the
/// volume and the file id (the Linux inode), like a file system without birth times.
fn birth_time_usable(dir: &Path) -> bool {
    crate::host::launch::wsl_location(&dir.to_string_lossy()).is_none()
}

/// Do two recorded path strings name the same folder (Windows: case-insensitively)?
fn same_key(a: &str, b: &str) -> bool {
    if cfg!(windows) { ferrum_platform::winpath::eq(a, b) } else { a == b }
}

fn parse_list(v: &Value, k: &str) -> Vec<Record> {
    v.get(k)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| match x {
                    Value::String(p) => Some(Record { path: p.clone(), id: None }),
                    Value::Object(o) => {
                        let path = o.get("path")?.as_str()?.to_string();
                        let btime = o.get("btime").and_then(|b| b.as_str().and_then(|s| s.parse().ok()).or_else(|| b.as_u64().map(u128::from)));
                        let id = match (o.get("dev").and_then(Value::as_u64), o.get("ino").and_then(Value::as_u64)) {
                            (Some(dev), Some(ino)) => Some(Identity { dev, ino, btime }),
                            _ => None,
                        };
                        Some(Record { path, id })
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn load_lists_from(f: &Path) -> (Vec<Record>, Vec<Record>) {
    let v = match read_optional(f, &ReadPolicy::config()) {
        Ok(Some(t)) => serde_json::from_str::<Value>(&t).unwrap_or(Value::Null),
        Ok(None) => Value::Null,
        Err(e) => {
            log::warn!("{}: {e}", f.display());
            Value::Null
        }
    };
    let (mut t, u) = (parse_list(&v, "trusted"), parse_list(&v, "untrusted"));
    // Rule 5: a trusted record for a folder that can never be trusted is ignored (a remote
    // folder's record by the Linux rules, decided on the key alone).
    t.retain(|r| match split_remote_key(&r.path) {
        Some((_, p)) => remote_refusal(p, None, false, false).is_none(),
        None => trust_refusal(Path::new(&r.path)).is_none(),
    });
    (t, u)
}

// ------------------------------------------------------------------------------- remote folders
//
// A folder inside a WSL distribution is recorded under its key `wsl+<distro>:<canonical
// Linux path>` (`ferrum_remote::path::remote_key`), with the identity the SERVER reports
// (device + inode + birth time of the folder inside the distribution). The rules are the
// local ones: the opened folder needs its own record (no inheritance), a replaced folder
// (identity mismatch) is undecided, and broad roots are refused by the Linux rules
// ([`remote_refusal`]): `/`, top-level folders, system folders, `/home` and every
// `/home/<user>`, the user's `$HOME` and its ancestors, `/mnt/*` (Windows drives),
// `/media/*`, `/run/media/*`, `/mnt/<drive>/Users[/<name>]`, mount points and folders that
// contain one.

/// `wsl+Ubuntu:/home/me` -> (`wsl+Ubuntu`, `/home/me`).
pub fn split_remote_key(k: &str) -> Option<(&str, &str)> {
    let (auth, path) = k.split_once(':')?;
    (crate::host::valid_key_prefix(auth) && path.starts_with('/')).then_some((auth, path))
}

/// Why the remote folder `path` (canonical Linux path; percent-encoded bytes are fine) can
/// never be trusted (`None`: it can). `home`: the distro user's `$HOME` when known.
pub fn remote_refusal(path: &str, home: Option<&str>, mount_point: bool, contains_mount: bool) -> Option<String> {
    let shown = crate::pathfmt::escape(path);
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    const SYSTEM: &[&str] = &["bin", "boot", "dev", "etc", "lib", "lib32", "lib64", "libx32", "opt", "proc", "root", "run", "sbin", "snap", "srv", "sys", "usr", "var", "nix", "lost+found"];
    match parts.as_slice() {
        [] | [_] => return Some(format!("'{shown}' is too close to the root of the file system")),
        ["home", _] => return Some(format!("'{shown}' is a user's home folder")),
        ["mnt", _] => return Some(format!("'{shown}' is a whole Windows drive or mounted disk")),
        ["media", _] | ["run", "media", ..] => return Some(format!("'{shown}' is a whole removable drive or mounted disk")),
        ["mnt", d, u] | ["mnt", d, u, _] if d.len() == 1 && u.eq_ignore_ascii_case("users") => return Some(format!("'{shown}' is a Windows user folder")),
        ["var", "tmp", ..] => {}
        [top, ..] if SYSTEM.contains(top) => return Some(format!("'{shown}' is a system folder")),
        _ => {}
    }
    if let Some(h) = home.map(|h| h.trim_end_matches('/')).filter(|h| !h.is_empty()) {
        let p = path.trim_end_matches('/');
        if p == h {
            return Some(format!("'{shown}' is your home folder in the distribution"));
        }
        if h.starts_with(p) && h.as_bytes().get(p.len()) == Some(&b'/') {
            return Some(format!("'{shown}' contains your home folder in the distribution"));
        }
        for sub in [".config", ".cache", ".local/share", ".local/state", ".ferrum-server"] {
            let d = format!("{h}/{sub}");
            if p == d || (d.starts_with(p) && d.as_bytes().get(p.len()) == Some(&b'/')) {
                return Some(format!("'{shown}' is or contains a configuration folder"));
            }
        }
    }
    if mount_point {
        return Some(format!("'{shown}' is a mount point (a whole disk or share)"));
    }
    if contains_mount {
        return Some(format!("'{shown}' contains a mount point"));
    }
    None
}

/// The folder facts of a server `PathInfo` answer for the opened folder.
pub fn remote_facts(info: &ferrum_remote::msg_types::PathInfo, canonical: ferrum_remote::RemotePath) -> crate::host::FolderFacts {
    let ident = ferrum_remote::path_identity(info).map(|(dev, ino, btime)| Identity { dev, ino, btime });
    crate::host::FolderFacts { canonical, ident, mount_point: info.mount_point, contains_mount: info.contains_mount, scratch: info.scratch }
}

/// The decision for the folder recorded under `key` whose identity is now `now` (rule 1:
/// only a record for exactly this folder counts).
pub fn decide_key_in(store: &Path, key: &str, now: Option<Identity>) -> Decision {
    let (t, u) = load_lists_from(store);
    if let Some(r) = find(&t, key) {
        return match (&r.id, &now) {
            (Some(id), Some(n)) if id.matches_trusted(n) => Decision::Trusted,
            _ => Decision::Undecided,
        };
    }
    match find(&u, key) {
        Some(r) => match (&r.id, &now) {
            (Some(id), Some(n)) if !id.matches(n) => Decision::Undecided,
            _ => Decision::Untrusted,
        },
        None => Decision::Undecided,
    }
}

pub fn decide_key(key: &str, now: Option<Identity>) -> Decision {
    decide_key_in(&file(), key, now)
}

/// Record the decision for the remote folder `key` with its server-reported identity.
/// `refusal`: why it can never be trusted ([`remote_refusal`] with the full facts).
pub fn record_key_to(store: &Path, key: &str, id: Option<Identity>, trusted: bool, refusal: Option<String>) -> std::io::Result<()> {
    if trusted && let Some(why) = refusal {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, why));
    }
    let (mut t, mut u) = load_lists_from(store);
    t.retain(|x| x.path != key);
    u.retain(|x| x.path != key);
    let rec = Record { path: key.to_string(), id };
    if trusted {
        t.push(rec);
    } else {
        u.push(rec);
    }
    write_lists(store, &t, &u)
}

/// What the trust service knows about the open remote folder.
fn remote_folder(wb: &Workbench) -> Option<(String, crate::host::FolderFacts, Option<String>)> {
    let r = wb.host.remote()?;
    let facts = r.facts.clone()?;
    let key = r.key_of(&facts.canonical);
    let home = r.env.as_ref().map(|e| e.home.display().into_owned());
    let refusal = remote_refusal(&facts.canonical.display(), home.as_deref(), facts.mount_point, facts.contains_mount);
    Some((key, facts, refusal))
}

/// The decision for the open remote folder (undecided until the server answered).
pub fn decide_remote_folder(wb: &Workbench) -> Decision {
    // A collaboration guest window is always restricted and never asks.
    if wb.host.is_collab() {
        return Decision::Untrusted;
    }
    match remote_folder(wb) {
        Some((key, facts, refusal)) => match decide_key(&key, facts.ident) {
            Decision::Trusted if refusal.is_some() => Decision::Undecided,
            d => d,
        },
        None => Decision::Undecided,
    }
}

/// Every recorded decision `(trusted, untrusted)` of the default store.
pub fn records() -> (Vec<Record>, Vec<Record>) {
    load_lists_from(&file())
}

/// Why `dir` can never be recorded as trusted (`None`: it can). Rule 5 of the module docs:
/// `/`, `$HOME`, fewer than 3 path components, system folders, the user's config / cache /
/// data folders and every ancestor of one of those.
pub fn trust_refusal(dir: &Path) -> Option<String> {
    let c = canonical(dir);
    if cfg!(windows) {
        if let Some(why) = windows_broad_root(&c.to_string_lossy(), &WinEnv::here()) {
            return Some(why);
        }
    } else if let Some(why) = unix_refusal(&c) {
        return Some(why);
    }
    if is_mount_point(&c) {
        return Some(format!("'{}' is a mount point (a whole disk or share)", crate::pathfmt::path(&c)));
    }
    let mut protected: Vec<(PathBuf, &str)> = Vec::new();
    if let Some(h) = dirs::home_dir() {
        protected.push((h, "your home folder"));
    }
    for (d, what) in [
        (dirs::config_dir(), "your configuration folder"),
        (dirs::cache_dir(), "your cache folder"),
        (dirs::data_dir(), "your data folder"),
        (dirs::data_local_dir(), "your data folder"),
        (dirs::state_dir(), "your state folder"),
        (Some(ferrum_workspace::settings::config_dir()), "Ferrum's configuration folder"),
    ] {
        if let Some(d) = d {
            protected.push((d, what));
        }
    }
    for (p, what) in protected {
        let pc = canonical(&p);
        if ferrum_platform::paths::starts_with(&pc, &c) {
            return Some(if ferrum_platform::paths::eq(&pc, &c) {
                format!("'{}' is {what}", crate::pathfmt::path(&c))
            } else {
                format!("'{}' contains {what}", crate::pathfmt::path(&c))
            });
        }
    }
    None
}

/// The Unix half of [`trust_refusal`] (before the mount point and protected-folder checks).
fn unix_refusal(c: &Path) -> Option<String> {
    if c.components().count() < 3 {
        return Some(format!("'{}' is too close to the root of the file system", crate::pathfmt::path(c)));
    }
    const SYSTEM: &[&str] = &[
        "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/libx32", "/opt", "/proc", "/root", "/run", "/sbin",
        "/snap", "/srv", "/sys", "/usr", "/var", "/nix", "/System", "/Library", "/Applications", "/private",
    ];
    if SYSTEM.iter().any(|s| c.starts_with(s)) && !c.starts_with("/var/tmp") && !c.starts_with("/private/tmp") {
        return Some(format!("'{}' is a system folder", crate::pathfmt::path(c)));
    }
    broad_root(c, running_under_wsl(), &mount_points())
}

/// What [`windows_broad_root`] needs to know about the machine (all Windows path strings).
#[derive(Clone, Debug, Default)]
pub struct WinEnv {
    /// `%SystemRoot%` (`C:\Windows`).
    pub system_root: String,
    /// `%ProgramFiles%`, `%ProgramFiles(x86)%`, `%ProgramW6432%`.
    pub program_files: Vec<String>,
    /// `%ProgramData%`.
    pub program_data: String,
}

impl WinEnv {
    fn here() -> WinEnv {
        let e = ferrum_platform::shell::env_here();
        let pd = std::env::var("ProgramData").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| r"C:\ProgramData".into());
        WinEnv { system_root: e.system_root, program_files: e.program_files, program_data: pd }
    }
}

/// Windows roots that are far too broad (or too dangerous) to trust, decided on the
/// canonical path string alone (see rule 5 in the module docs). Pure, so it is tested on
/// every platform. The user's own folders (`%USERPROFILE%`, `%APPDATA%`, `%LOCALAPPDATA%`,
/// Ferrum's configuration) are added by [`trust_refusal`] as on Unix.
pub fn windows_broad_root(c: &str, env: &WinEnv) -> Option<String> {
    use ferrum_platform::winpath::{self, Prefix};
    let p = winpath::parse(c);
    let shown = winpath::display(&p);
    if !p.is_absolute() || matches!(p.prefix, Prefix::Device(_)) {
        return Some(format!("'{shown}' is not a folder on a drive or share"));
    }
    let parts: Vec<&str> = p.parts.iter().map(String::as_str).collect();
    let is = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    if let Prefix::Unc { server, share } = &p.prefix {
        if share.is_empty() {
            return Some(format!("'{shown}' is a whole network server"));
        }
        // A WSL distribution's file system: the Linux rules for the path inside it.
        if is(server, "wsl$") || is(server, "wsl.localhost") {
            return wsl_inner_refusal(&parts).map(|why| format!("'{shown}' {why} inside the WSL distribution '{share}'"));
        }
        return match parts.len() {
            0 => Some(format!("'{shown}' is a whole network share")),
            1 => Some(format!("'{shown}' is too close to the root of the share")),
            _ => None,
        };
    }
    match parts.as_slice() {
        [] => return Some(format!("'{shown}' is a whole drive")),
        [u] if is(u, "Users") => return Some(format!("'{shown}' holds every user's home folder")),
        [u, _] if is(u, "Users") => return Some(format!("'{shown}' is a user's home folder")),
        [top, ..] if ["$Recycle.Bin", "System Volume Information", "Recovery", "$WinREAgent", "Config.Msi"].iter().any(|x| is(top, x)) => {
            return Some(format!("'{shown}' is a system folder"));
        }
        [_] => return Some(format!("'{shown}' is too close to the root of the drive")),
        _ => {}
    }
    let system = std::iter::once(&env.system_root).chain(env.program_files.iter()).chain(std::iter::once(&env.program_data));
    if system.filter(|s| !s.is_empty()).any(|s| winpath::starts_with(c, s)) {
        return Some(format!("'{shown}' is a system folder"));
    }
    None
}

/// Linux rules for a path inside a WSL distribution (`parts` below its root).
fn wsl_inner_refusal(parts: &[&str]) -> Option<&'static str> {
    const SYSTEM: &[&str] = &["bin", "boot", "dev", "etc", "lib", "lib32", "lib64", "libx32", "opt", "proc", "root", "run", "sbin", "snap", "srv", "sys", "usr", "var", "nix", "mnt"];
    match parts {
        [] | [_] => Some("is too close to the root of the file system"),
        ["home", _] => Some("is a user's home folder"),
        ["var", "tmp", ..] => None,
        [top, ..] if SYSTEM.contains(top) => Some("is a system folder"),
        _ => None,
    }
}

/// Is this a WSL system (Windows drives under `/mnt/<drive>`)?
fn running_under_wsl() -> bool {
    std::env::var_os("WSL_DISTRO_NAME").is_some()
        || std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|s| s.to_ascii_lowercase().contains("microsoft"))
}

/// Every mount point of this system (`/proc/self/mountinfo`; empty where it does not exist).
fn mount_points() -> Vec<PathBuf> {
    let Ok(t) = std::fs::read_to_string("/proc/self/mountinfo") else { return Vec::new() };
    t.lines()
        .filter_map(|l| l.split(' ').nth(4))
        .map(|p| {
            // mountinfo escapes space, tab, newline and backslash as three octal digits after a backslash.
            let mut out: Vec<u8> = Vec::new();
            let b = p.as_bytes();
            let mut i = 0;
            while i < b.len() {
                if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(u8::is_ascii_digit) {
                    out.push(u8::from_str_radix(&p[i + 1..i + 4], 8).unwrap_or(b'?'));
                    i += 4;
                } else {
                    out.push(b[i]);
                    i += 1;
                }
            }
            PathBuf::from(String::from_utf8_lossy(&out).into_owned())
        })
        .collect()
}

/// The folder's device differs from its parent's: it is the root of another file system.
/// (Windows: the volume serial number differs: a volume mounted in a folder.)
fn is_mount_point(dir: &Path) -> bool {
    ferrum_platform::fsid::is_mount_point(dir)
}

/// Roots that are far too broad to trust, decided on the path alone (`c` is canonical):
/// the children of `/mnt`, `/media`, `/run/media` and `/home` (whole drives, removable
/// media, other users' homes), a mount point or any ancestor of one (`mounts`), and under
/// WSL a Windows drive's `Users` folder and each Windows home (`/mnt/<drive>/Users/<name>`).
/// (A mount point itself is also caught by the device check in [`trust_refusal`].)
fn broad_root(c: &Path, wsl: bool, mounts: &[PathBuf]) -> Option<String> {
    let comps: Vec<String> = c.components().filter_map(|x| match x {
        std::path::Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
        _ => None,
    }).collect();
    let shown = crate::pathfmt::path(c);
    let parts: Vec<&str> = comps.iter().map(String::as_str).collect();
    match parts.as_slice() {
        ["mnt", _] => return Some(format!("'{shown}' is a whole drive or mounted disk")),
        ["media", _] | ["run", "media", _] => return Some(format!("'{shown}' is a whole removable drive or mounted disk")),
        ["home", _] => return Some(format!("'{shown}' is a user's home folder")),
        ["mnt", d, rest @ ..] if wsl && d.len() == 1 && matches!(rest, [u] | [u, _] if u.eq_ignore_ascii_case("users")) => {
            return Some(format!("'{shown}' is a Windows user folder"));
        }
        _ => {}
    }
    if let Some(m) = mounts.iter().find(|m| m.starts_with(c) && m.components().count() > 1) {
        return Some(if m == c {
            format!("'{shown}' is a mount point (a whole disk or share)")
        } else {
            format!("'{shown}' contains the mount point '{}'", crate::pathfmt::path(m))
        });
    }
    None
}

/// An extra warning for folders people keep other people's files in (the Downloads,
/// Desktop or Documents folder itself; subfolders are ordinary project folders).
pub fn broad_folder_note(dir: &Path) -> Option<String> {
    let dirs_: Vec<(PathBuf, &str)> = [(dirs::download_dir(), "Downloads"), (dirs::desktop_dir(), "Desktop"), (dirs::document_dir(), "Documents")]
        .into_iter()
        .filter_map(|(d, w)| d.map(|d| (d, w)))
        .collect();
    broad_folder_note_in(dir, &dirs_)
}

fn broad_folder_note_in(dir: &Path, special: &[(PathBuf, &str)]) -> Option<String> {
    let c = canonical(dir);
    special.iter().find(|(d, _)| ferrum_platform::paths::eq(&canonical(d), &c)).map(|(_, what)| {
        format!("This is your {what} folder, which usually holds files from many sources: trust a specific project folder inside it instead.")
    })
}

/// A sentence for the trust prompt when the folder's identity cannot include a birth time.
pub fn weak_identity_note(dir: &Path) -> Option<&'static str> {
    if ferrum_platform::fsid::is_remote(dir) {
        return Some(
            "This folder is on a network share: the file server reports its identity, so Ferrum cannot reliably tell it from a different folder later created in its place.",
        );
    }
    identity_full(dir).filter(|i| i.btime.is_none()).map(|_| {
        "This file system reports no creation time, so Ferrum cannot tell this folder from a different one later created in its place: identity checking is weaker here."
    })
}

fn find<'a>(l: &'a [Record], key: &str) -> Option<&'a Record> {
    l.iter().find(|r| same_key(&r.path, key))
}

/// The decision of the record for exactly `dir` (already canonical) in `(t, u)`.
fn exact(t: &[Record], u: &[Record], dir: &Path) -> Option<Decision> {
    let key = dir.to_string_lossy();
    let (tr, ur) = (find(t, &key), find(u, &key));
    if tr.is_none() && ur.is_none() {
        return None;
    }
    let now = identity_full(dir);
    if let Some(r) = tr {
        return Some(match (&r.id, &now) {
            (Some(id), Some(n)) if id.matches_trusted(n) => Decision::Trusted,
            // Replaced folder, a record without identity, or a record without birth time
            // for a folder that now has one: ask again.
            _ => Decision::Undecided,
        });
    }
    let r = ur?;
    Some(match (&r.id, &now) {
        (Some(id), Some(n)) if !id.matches(n) => Decision::Undecided,
        _ => Decision::Untrusted,
    })
}

/// The open folder (rule 1 is applied for every path inside it).
static OPEN_FOLDER: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Tell the trust service which folder is open (`open_folder` / close).
pub fn set_open_folder(root: Option<&Path>) {
    let mut g = OPEN_FOLDER.lock().unwrap_or_else(|e| e.into_inner());
    *g = root.map(canonical);
}

fn open_folder() -> Option<PathBuf> {
    OPEN_FOLDER.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// **The** trust decision for a file or folder `path` (see the module docs for the rules).
pub fn decide(path: &Path) -> Decision {
    let store = file();
    if let Some(root) = open_folder()
        && ferrum_platform::paths::starts_with(&canonical(path), &root)
    {
        // Rule 1: inside the open folder nothing is trusted unless the folder itself is.
        match decide_open_folder_in(&store, &root) {
            Decision::Trusted => {}
            other => return other,
        }
    }
    decide_in(&store, path)
}

/// Rule 1: the decision for a folder opened as the workspace — only a record for exactly
/// that folder counts (no inheritance from a trusted parent).
pub fn decide_open_folder(root: &Path) -> Decision {
    decide_open_folder_in(&file(), root)
}

/// [`decide_open_folder`] against an explicit decision file.
pub fn decide_open_folder_in(store: &Path, root: &Path) -> Decision {
    let (t, u) = load_lists_from(store);
    exact(&t, &u, &canonical(root)).unwrap_or(Decision::Undecided)
}

/// Rule 2 against an explicit decision file: the nearest recorded ancestor decides.
pub fn decide_in(store: &Path, path: &Path) -> Decision {
    let (trusted, untrusted) = load_lists_from(store);
    if trusted.is_empty() && untrusted.is_empty() {
        return Decision::Undecided;
    }
    let canon = canonical(path);
    let start = if canon.is_dir() { canon.as_path() } else { canon.parent().unwrap_or(canon.as_path()) };
    for a in start.ancestors() {
        if let Some(d) = exact(&trusted, &untrusted, a) {
            return d;
        }
    }
    Decision::Undecided
}

/// Rule 6: a folder recorded untrusted strictly inside `root` (a server rooted at `root`
/// would read it), if any.
pub fn untrusted_inside(root: &Path) -> Option<PathBuf> {
    untrusted_inside_in(&file(), root)
}

/// [`untrusted_inside`] against an explicit decision file.
pub fn untrusted_inside_in(store: &Path, root: &Path) -> Option<PathBuf> {
    let (_, u) = load_lists_from(store);
    let root = canonical(root);
    use ferrum_platform::paths;
    u.iter().map(|r| PathBuf::from(&r.path)).find(|p| !paths::eq(p, &root) && paths::starts_with(p, &root) && p.exists())
}

/// May code from `path` run / its settings apply? (`decide(path) == Trusted`.)
pub fn code_allowed(path: &Path) -> bool {
    decide(path) == Decision::Trusted
}

/// The recorded decision for exactly this folder (`None` = undecided).
pub fn recorded(root: &Path) -> Option<bool> {
    match decide_open_folder(root) {
        Decision::Trusted => Some(true),
        Decision::Untrusted => Some(false),
        Decision::Undecided => None,
    }
}

/// Persist the decision for folder `root` (the error says why it was not recorded).
pub fn record(root: &Path, trusted: bool) -> Result<(), String> {
    if trusted && crate::agent_mode::scratch::is_scratch(root) {
        return Err(SCRATCH_REFUSAL.to_string());
    }
    record_to(&file(), root, trusted).map_err(|e| {
        log::warn!("cannot save workspace trust: {e}");
        e.to_string()
    })
}

fn write_lists(store: &Path, t: &[Record], u: &[Record]) -> std::io::Result<()> {
    let to_json = |l: &[Record]| -> Vec<Value> {
        l.iter()
            .map(|r| match r.id {
                Some(Identity { dev, ino, btime }) => {
                    let mut v = json!({ "path": r.path, "dev": dev, "ino": ino });
                    if let Some(b) = btime {
                        v["btime"] = json!(b.to_string());
                    }
                    v
                }
                None => json!({ "path": r.path }),
            })
            .collect()
    };
    if let Some(dir) = store.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(&json!({ "trusted": to_json(t), "untrusted": to_json(u) })).unwrap_or_default();
    ferrum_workspace::util::write_atomic(store, text.as_bytes())
}

/// [`record`] into an explicit decision file (tests use it to pre-record a decision).
/// Trusting a folder [`trust_refusal`] names is refused with `InvalidInput`.
pub fn record_to(store: &Path, root: &Path, trusted: bool) -> std::io::Result<()> {
    let canon = canonical(root);
    if trusted && let Some(why) = trust_refusal(&canon) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, why));
    }
    let k = canon.to_string_lossy().into_owned();
    let (mut t, mut u) = load_lists_from(store);
    t.retain(|x| !same_key(&x.path, &k));
    u.retain(|x| !same_key(&x.path, &k));
    let rec = Record { path: k, id: identity_full(&canon) };
    if trusted {
        t.push(rec);
    } else {
        u.push(rec);
    }
    write_lists(store, &t, &u)
}

/// Remove the recorded decision for exactly `path` (both lists).
pub fn forget_to(store: &Path, path: &str) -> std::io::Result<()> {
    let (mut t, mut u) = load_lists_from(store);
    t.retain(|x| !same_key(&x.path, path));
    u.retain(|x| !same_key(&x.path, path));
    write_lists(store, &t, &u)
}

/// Settings read from the user layer only, in every folder, trusted or not:
/// a workspace must not change who can reach the host or what is excluded.
/// `crate::collab::setting` is how they are read.
pub const USER_ONLY_KEYS: &[&str] = &["ferrum.collab.", "ferrum.startupMode", "ferrum.agentMode.", "ferrum.components.", "ferrum.features.", "ferrum.vault.", "ferrum.window.renderer", "ferrum.terminal."];

/// Settings whose workspace (`.vscode/settings.json`) value is ignored while the folder is
/// untrusted: anything that selects a program, its arguments / environment, a resource
/// limit, server-side code paths, or a destructive file-operation mode.
pub fn is_restricted_key(k: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "ferrum.lsp",
        // Resource limits and idle shutdown of language servers: a workspace must neither
        // lift / disable them nor set them so low that every server dies on start.
        "ferrum.languageServer.",
        "terminal.integrated.",
        "terminal.external.",
        // What Ctrl+C and Ctrl+V do in a terminal.
        "ferrum.terminal.",
        "git.",
        "files.enableTrash",
        "explorer.confirmDelete",
        "editor.formatOnSave",
        "editor.codeActionsOnSave",
        // Which programs show file dialogs (WSL: powershell.exe).
        "ferrum.dialogs.",
        // Crash recovery: a workspace must not disable it, shrink it or redirect it.
        "ferrum.journal.",
        // AI agents: which agent runs, its mode / model, the command allowlist, sensitive
        // paths, custom agents. The agent module reads them from the user layer only
        // (trusted or not); this keeps every other accessor honest too.
        "ferrum.agent.",
        "agent.",
        // Routines: which cloud services Ferrum lists (Codex Cloud, Claude Code's routines,
        // whose refresh costs tokens) is the user's choice only.
        "ferrum.routines.",
        // Agent Mode: how Ferrum starts and the chat-first window's own settings are the
        // user's choice only.
        "ferrum.startupMode",
        "ferrum.agentMode.",
        // Whether Ferrum loads a graphics driver: the user's choice only
        // (`ferrum_workspace::Settings::renderer_setting` reads the user layer in every folder).
        "ferrum.window.renderer",
    ];
    if PREFIXES.iter().any(|p| k == p.trim_end_matches('.') || k.starts_with(p)) {
        return true;
    }
    // Future keys whose value names a program or its invocation.
    let last = k.rsplit('.').next().unwrap_or(k).to_ascii_lowercase();
    ["path", "command", "executable", "program", "shell", "args", "env", "cwd", "server"]
        .iter()
        .any(|w| last.contains(w))
}

/// Load the settings for `root` with the trust restriction already applied (no accessor
/// can observe an unrestricted workspace value before trust is decided).
pub fn load_settings(root: Option<&Path>, trusted: bool) -> Settings {
    let mut s = Settings::load_default(root);
    s.set_workspace_restriction(if trusted { None } else { Some(is_restricted_key) });
    s
}

impl Workbench {
    /// Is the open folder trusted (its workspace settings honoured, its Git hooks run,
    /// servers rooted at it allowed)? A cache of [`decide_open_folder`] for the root,
    /// refreshed on open and on every trust change. No folder: there is no workspace layer
    /// to restrict (true); language servers for individual files ask [`decide`] themselves.
    pub fn is_trusted(&self) -> bool {
        self.workspace.is_none() || self.trust.trusted
    }

    /// May agents run in the open folder? [`Workbench::is_trusted`], or the folder is a
    /// scratch folder of Agent Mode. Used ONLY by the agent
    /// layer's own gates (availability, the runtime's trust flag, detection, the history
    /// requests, Customize operations on the user's own items); every other feature keeps
    /// [`Workbench::is_trusted`], which is false in a scratch folder.
    pub fn agents_trusted(&self) -> bool {
        self.is_trusted() || (self.workspace.is_some() && self.trust.scratch)
    }

    /// Decide trust for the open folder (`persist`: remember the decision).
    pub fn set_workspace_trust(&mut self, cx: &mut Cx, trusted: bool, persist: bool) {
        let Some(root) = self.workspace.as_ref().map(|w| w.root.clone()) else { return };
        if self.trust.scratch {
            // never trusted, never recorded: the state stays what the path says
            if trusted {
                self.notify(Level::Warning, SCRATCH_REFUSAL);
            }
            return;
        }
        let now = match &root {
            crate::host::HostPath::Local(local) => {
                if persist && let Err(why) = record(local, trusted) {
                    self.notify(Level::Warning, &format!("Not trusted: {why}. Open and trust the specific project folder instead."));
                    return;
                }
                // Re-read through the decision function (identity included) when persisted.
                if persist { decide_open_folder(local) == Decision::Trusted } else { trusted }
            }
            crate::host::HostPath::Remote(_) => {
                let Some((key, facts, refusal)) = remote_folder(self) else { return };
                if persist && let Err(why) = record_key_to(&file(), &key, facts.ident, trusted, refusal) {
                    self.notify(Level::Warning, &format!("Not trusted: {why}. Open and trust the specific project folder instead."));
                    return;
                }
                if persist { decide_remote_folder(self) == Decision::Trusted } else { trusted }
            }
        };
        let was = self.trust.trusted;
        if now && !was {
            // newly trusted by the user, maybe another folder at a path accepted before: what
            // was accepted there does not count for this one
            crate::agent::guard::forget_accepted(self);
        }
        self.trust = TrustState { root: Some(root), trusted: now, decided: self.trust.decided || persist, scratch: false };
        self.trust_changed(cx, was);
    }

    /// Re-apply everything that depends on trust after a decision changed: the settings
    /// restriction (and a re-read of both settings layers), Git hooks, the SCM view, the
    /// language servers (all stopped when trust was revoked; skipped documents are
    /// reconsidered when it was granted).
    pub(crate) fn trust_changed(&mut self, cx: &mut Cx, was_trusted: bool) {
        let trusted = self.trust.trusted;
        self.settings.set_workspace_restriction(if trusted { None } else { Some(is_restricted_key) });
        self.settings.reload_from_disk();
        if let Some(ws) = self.workspace.as_mut() {
            ws.git.set_trusted(trusted);
        }
        crate::scm::trust_changed(self, trusted);
        crate::lsp::trust_changed(self, was_trusted && !trusted);
        crate::agent::trust_changed(self, trusted);
        // The configuration answered to servers depends on trust (lsp::config).
        crate::lsp::settings_changed(self);
        if was_trusted != trusted {
            self.apply_settings(cx);
            self.notify(
                Level::Info,
                if trusted {
                    "Folder trusted: language servers, workspace settings and Git hooks are enabled."
                } else {
                    "Restricted Mode: language servers and Git hooks are off. Risky folder settings are ignored."
                },
            );
        }
        self.update_builtin_status();
        cx.request_redraw();
    }

    /// Called when a folder opens: apply the recorded decision, or show the trust prompt.
    pub(crate) fn prompt_trust_if_undecided(&mut self) {
        let Some(root) = self.workspace.as_ref().map(|w| w.root.clone()) else { return };
        if self.trust.decided {
            return;
        }
        match root {
            crate::host::HostPath::Local(p) => self.show_modal(trust_modal(&p)),
            crate::host::HostPath::Remote(_) => {
                if let Some(m) = remote_trust_modal(self) {
                    self.show_modal(m);
                }
            }
        }
    }

    /// `Workspaces: Manage Workspace Trust`.
    pub fn manage_trust(&mut self) {
        let Some(host_root) = self.workspace.as_ref().map(|w| w.root.clone()) else {
            if self.active_doc_id().and_then(|d| self.docs.get(d)).and_then(|d| d.path()).is_some() {
                self.trust_file_folder();
            } else {
                self.notify(Level::Info, "Open a folder first.");
            }
            return;
        };
        if self.trust.scratch {
            self.notify(Level::Info, SCRATCH_REFUSAL);
            return;
        }
        let root = match host_root {
            crate::host::HostPath::Local(p) => p,
            crate::host::HostPath::Remote(_) => {
                if self.is_trusted() {
                    let Some((key, facts, _)) = remote_folder(self) else { return };
                    let r2 = self.workspace.as_ref().map(|w| w.root.clone());
                    let m = Modal::new(
                        "This folder is trusted.",
                        "Language servers, Git hooks and all folder settings are on. Stop trusting to go back to Restricted Mode.",
                        &["Stop Trusting", "Cancel"],
                        1,
                        move |wb, cx, c| {
                            if c == 0 && wb.is_open_remote_folder(&key, facts.ident) {
                                wb.set_workspace_trust(cx, false, true);
                            }
                        },
                    );
                    self.show_modal(match r2 {
                        Some(r) => m.for_folder(r),
                        None => m,
                    });
                } else if let Some(m) = remote_trust_modal(self) {
                    self.show_modal(m);
                }
                return;
            }
        };
        if self.is_trusted() {
            let id = identity_full(&root);
            let r2 = root.clone();
            self.show_modal(
                Modal::new(
                    "This folder is trusted.",
                    "Language servers, Git hooks and all folder settings are on. Stop trusting to go back to Restricted Mode.",
                    &["Stop Trusting", "Cancel"],
                    1,
                    move |wb, cx, c| {
                        if c == 0 && wb.is_open_folder(&r2, id) {
                            wb.set_workspace_trust(cx, false, true);
                        }
                    },
                )
                .for_folder(root.as_path()),
            );
        } else {
            self.show_modal(trust_modal(&root));
        }
    }

    /// Is `root` (with identity `id`) still the open folder? Dialog callbacks about a
    /// folder check this so an answer never applies to a different folder.
    pub fn is_open_folder(&self, root: &Path, id: Option<Identity>) -> bool {
        self.workspace.as_ref().is_some_and(|w| w.root.as_local() == Some(root)) && identity_full(root) == id
    }

    /// The remote counterpart of [`Workbench::is_open_folder`]: the open remote folder still
    /// has record key `key` and the identity the server reported when the dialog was made.
    pub fn is_open_remote_folder(&self, key: &str, id: Option<Identity>) -> bool {
        remote_folder(self).is_some_and(|(k, facts, _)| k == key && facts.ident == id)
            && self.workspace.as_ref().is_some_and(|w| w.root.is_remote())
    }

    /// `Workspaces: Trust the Folder of the Active File`: for a file outside every trusted
    /// folder (a loose file, a file of another folder). Files of the open folder use the
    /// folder's own decision ([`Workbench::manage_trust`]). Folders that can never be
    /// trusted ([`trust_refusal`]: `/`, `$HOME`, config folders...) are refused with a hint.
    pub fn trust_file_folder(&mut self) {
        let Some(path) = self.active_doc_id().and_then(|d| self.docs.get(d)).and_then(|d| d.path().map(Path::to_path_buf)) else {
            self.notify(Level::Info, "Open a file first.");
            return;
        };
        if let Some(root) = self.workspace.as_ref().and_then(|w| w.local_root())
            && ferrum_platform::paths::starts_with(&path, &root)
        {
            self.manage_trust();
            return;
        }
        let Some(dir) = path.parent().map(Path::to_path_buf) else { return };
        if decide(&dir) == Decision::Trusted {
            self.notify(Level::Info, &format!("'{}' is already trusted.", crate::pathfmt::path(&dir)));
            return;
        }
        if let Some(why) = trust_refusal(&dir) {
            self.notify(
                Level::Warning,
                &format!("Cannot trust this file's folder: {why}. Trusting it would also trust every project below it; open the specific project folder and trust that instead."),
            );
            return;
        }
        let shown = crate::pathfmt::path(&dir);
        let id = identity_full(&dir);
        let mut detail = format!(
            "'{shown}' and every file below it will be trusted for loose files: language servers may start for \
             its files and run code from it (build scripts, macros). Folders below it that you open as a \
             workspace still ask on their own. Trust only folders from a source you know."
        );
        for extra in broad_folder_note(&dir).into_iter().chain(weak_identity_note(&dir).map(str::to_string)) {
            detail.push('\n');
            detail.push_str(&extra);
        }
        self.show_modal(
            Modal::new(
                "Trust the folder of this file?",
                &detail,
                &["Trust Folder", "Cancel"],
                1,
                move |wb, _cx, c| {
                    if c != 0 {
                        return;
                    }
                    if identity_full(&dir) != id {
                        wb.notify(Level::Warning, "The folder changed while the dialog was open; nothing was trusted.");
                        return;
                    }
                    match record(&dir, true) {
                        Ok(()) => {
                            crate::lsp::trust_changed(wb, false);
                            wb.notify(Level::Info, &format!("Trusted '{}'.", crate::pathfmt::path(&dir)));
                        }
                        Err(e) => wb.notify(Level::Warning, &format!("Not trusted: {e}")),
                    }
                },
            )
            .irreversible(0),
        );
    }

    /// `Workspaces: Manage Trusted Folders`: every recorded decision in a picker; picking
    /// one asks to remove it.
    pub fn manage_trusted_folders(&mut self) {
        let (t, u) = records();
        if t.is_empty() && u.is_empty() {
            self.notify(Level::Info, "No trust decisions are recorded.");
            return;
        }
        let mut items = Vec::new();
        for (r, trusted) in t.iter().map(|r| (r, true)).chain(u.iter().map(|r| (r, false))) {
            let p = Path::new(&r.path);
            // A remote folder's identity can only be checked through its server: never ask
            // the local file system about a `wsl+<distro>:` key.
            let remote = split_remote_key(&r.path).is_some();
            let valid = remote
                || identity_full(p).is_some_and(|now| r.id.is_some_and(|id| if trusted { id.matches_trusted(&now) } else { id.matches(&now) }));
            items.push(crate::quick_input::QuickItem {
                label: if remote { crate::pathfmt::escape(&r.path) } else { crate::pathfmt::path(p) },
                description: format!(
                    "{}{} — select to remove",
                    if trusted { "trusted" } else { "not trusted" },
                    if valid { "" } else { " (folder replaced or missing: ignored)" }
                ),
                id: format!("{}\u{0}{}", if trusted { "t" } else { "u" }, r.path),
                ..Default::default()
            });
        }
        crate::quick_input::open_pick(self, "Recorded trust decisions (select one to remove it)", items, |wb, _cx, it| {
            let Some((_, path)) = it.id.split_once('\u{0}') else { return };
            let path = path.to_string();
            let shown = crate::pathfmt::path(Path::new(&path));
            wb.show_modal(
                Modal::new(
                    "Remove this trust decision?",
                    &format!("'{shown}' will be undecided again: it is treated as not trusted, and opening it asks again."),
                    &["Remove Decision", "Cancel"],
                    1,
                    move |wb, cx, c| {
                        if c != 0 {
                            return;
                        }
                        if let Err(e) = forget_to(&file(), &path) {
                            wb.notify(Level::Error, &format!("Could not update the trust decisions: {e}"));
                            return;
                        }
                        // (also for a folder that is not open)
                        crate::agent::guard::forget_folder(&path);
                        wb.refresh_trust(cx);
                        wb.notify(Level::Info, &format!("Removed the trust decision for '{}'.", crate::pathfmt::path(Path::new(&path))));
                    },
                )
                .safe(0),
            );
        });
    }

    /// Re-read the decision for the open folder (after records changed) and re-apply.
    pub fn refresh_trust(&mut self, cx: &mut Cx) {
        let was = self.trust.trusted;
        if let Some(root) = self.workspace.as_ref().map(|w| w.root.clone()) {
            self.trust = match &root {
                crate::host::HostPath::Local(p) => TrustState::of_local_folder(p),
                crate::host::HostPath::Remote(_) => {
                    let d = decide_remote_folder(self);
                    TrustState { root: Some(root.clone()), trusted: d == Decision::Trusted, decided: d != Decision::Undecided, scratch: false }
                }
            };
        }
        // Loose-file servers may have lost their folder's trust: restart from scratch.
        crate::lsp::stop_all(self, "trust decisions changed");
        self.trust_changed(cx, was);
    }
}

/// `workbench.trust.manage` / `workbench.trust.trustFileFolder` /
/// `workbench.trust.manageFolders` (palette) and the scripted-test-only `workbench.trust.set`.
pub fn register_commands(wb: &mut Workbench) {
    wb.commands.register(
        crate::commands::Command::new("workbench.trust.manage", "Manage Workspace Trust", |wb, _cx, _| wb.manage_trust()).category("Workspaces"),
    );
    wb.commands.register(
        crate::commands::Command::new("workbench.trust.trustFileFolder", "Trust the Folder of the Active File", |wb, _cx, _| {
            wb.trust_file_folder()
        })
        .category("Workspaces"),
    );
    wb.commands.register(
        crate::commands::Command::new("workbench.trust.manageFolders", "Manage Trusted Folders", |wb, _cx, _| wb.manage_trusted_folders())
            .category("Workspaces"),
    );
    // Scripted tests only (never registered in a normal window, never reachable from
    // external provenance): {"trusted": true|false}.
    wb.commands.register(
        crate::commands::Command::new("workbench.trust.set", "Set Workspace Trust", |wb, cx, a| {
            wb.set_workspace_trust(cx, a.get("trusted").and_then(Value::as_bool).unwrap_or(false), true)
        })
        .test_only(),
    );
}

/// The trust prompt for `root`. The dialog carries the folder AND its identity: the answer
/// applies only if that exact folder is still the open one (a folder switch also drops the
/// dialog, see `Modal::for_folder`), so it can never record a different folder.
fn trust_modal(root: &Path) -> Modal {
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.display().to_string());
    let name = crate::pathfmt::middle(&crate::pathfmt::escape(&name), 60);
    let id = identity_full(root);
    let r2 = root.to_path_buf();
    // "Don't Trust" (the cancel button) is the default; "Trust Folder" is irreversible: it
    // needs a click, or a deliberate focus move + Enter after the input guard (`modal.rs`).
    // One sentence; the full explanation behind "Learn more"; the safety
    // notes always visible.
    let notes: Vec<String> = broad_folder_note(root).into_iter().chain(weak_identity_note(root).map(str::to_string)).collect();
    Modal::new(
        "Do you trust the authors of the files in this folder?",
        &trust_sentence(&format!("'{name}'")),
        &["Trust Folder", "Don't Trust"],
        1,
        move |wb, cx, c| {
            if !wb.is_open_folder(&r2, id) {
                log::warn!("trust prompt for {} answered after the folder changed: ignored", r2.display());
                wb.notify(Level::Warning, "The folder changed while the dialog was open; the answer was ignored. Open the folder again to be asked.");
                return;
            }
            wb.set_workspace_trust(cx, c == 0, true)
        },
    )
    .irreversible(0)
    .for_folder(root)
    .with_learn_more(trust_explanation(&format!("'{name}'")))
    .with_notes(notes)
}

/// The trust dialog's body; `who` is the quoted folder name.
fn trust_sentence(who: &str) -> String {
    format!(
        "If you trust {who}, Ferrum runs its language servers, Git hooks, workspace settings and agent configuration. \
         In Restricted Mode none of these run."
    )
}

/// The full explanation behind the trust dialog's "Learn more" (unchanged text).
fn trust_explanation(who: &str) -> String {
    format!(
        "{who} may hold code or settings that run programs. In Restricted Mode no language server starts and \
         Git hooks are off. Folder settings for terminals, language servers, format on save and file deletion are \
         ignored (yours apply). Trust covers this folder only: a parent folder you trusted does not trust it, and \
         folders opened below it ask on their own. Only trust folders from a source you know. Coding agents started \
         here may also follow the folder's own agent files (CLAUDE.md, .claude/, .mcp.json, AGENTS.md, .codex/). \
         Those can pre-approve actions, run hooks and start tools. Ferrum shows what it found before each agent starts."
    )
}

/// The trust prompt for the open REMOTE folder: the same dialog as for a local folder, with
/// the folder named by its Linux path and the distribution. The answer applies only while
/// that folder (same key, same server-reported identity) is still the open one.
fn remote_trust_modal(wb: &Workbench) -> Option<Modal> {
    let (key, facts, refusal) = remote_folder(wb)?;
    let r = wb.host.remote()?;
    let name = facts.canonical.file_name().map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_else(|| facts.canonical.display().into_owned());
    let name = crate::pathfmt::middle(&crate::pathfmt::escape(&name), 60);
    let who = format!("'{name}' (in {})", r.label());
    let mut notes = Vec::new();
    if let Some(why) = &refusal {
        notes.push(format!("This folder cannot be trusted: {why}. Open and trust the specific project folder instead."));
    }
    if facts.ident.is_some_and(|i| i.btime.is_none()) {
        notes.push("This file system reports no creation time, so Ferrum cannot tell this folder from a different one later created in its place: identity checking is weaker here.".to_string());
    }
    let id = facts.ident;
    let k2 = key.clone();
    let root = wb.workspace.as_ref().map(|w| w.root.clone())?;
    Some(
        Modal::new(
            "Do you trust the authors of the files in this folder?",
            &trust_sentence(&who),
            &["Trust Folder", "Don't Trust"],
            1,
            move |wb, cx, c| {
                if !wb.is_open_remote_folder(&k2, id) {
                    log::warn!("trust prompt for {k2} answered after the folder changed: ignored");
                    wb.notify(Level::Warning, "The folder changed while the dialog was open; the answer was ignored. Open the folder again to be asked.");
                    return;
                }
                wb.set_workspace_trust(cx, c == 0, true)
            },
        )
        .irreversible(0)
        .for_folder(root)
        .with_learn_more(trust_explanation(&who))
        .with_notes(notes),
    )
}

/// Status bar: the "Restricted Mode" item while the folder is untrusted.
pub fn decorate_status(wb: &mut Workbench) {
    if wb.is_trusted() {
        wb.status.remove("status.workspace.trust");
        return;
    }
    let scratch = wb.trust.scratch;
    let mut it = StatusItem::new("status.workspace.trust", if scratch { "Scratch folder" } else { "Restricted Mode" }).left(1000).command("workbench.trust.manage");
    it.tooltip = if scratch {
        "Workspace features are off in a scratch folder".into()
    } else {
        "Restricted Mode: language servers and Git hooks are off. Risky folder settings are ignored. Click to manage trust.".into()
    };
    it.background = Some(wb.theme.status_warning_bg);
    it.color = Some(wb.theme.status_warning_fg);
    wb.status.set(it);
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_renderer_setting_is_user_only_and_restricted() {
        assert!(super::USER_ONLY_KEYS.iter().any(|p| "ferrum.window.renderer".starts_with(p)));
        assert!(super::is_restricted_key("ferrum.window.renderer"));
        assert!(super::is_restricted_key("ferrum.terminal.ctrlCopyPaste"));
    }

    use super::*;

    /// The decision function's rules: nearest recorded ancestor wins (nested untrusted inside
    /// trusted is untrusted), identity mismatch / identity-less trusted record = undecided,
    /// no record = undecided, files decide by their folder.
    #[test]
    fn decision_rules() {
        let d = tempfile::tempdir().unwrap();
        let base = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let store = base.join("trust.json");
        let (ws, sub, other) = (base.join("ws"), base.join("ws/sub"), base.join("other"));
        for p in [&ws, &sub, &other] {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(sub.join("f.rs"), "").unwrap();
        assert_eq!(decide_in(&store, &ws), Decision::Undecided);
        record_to(&store, &ws, true).unwrap();
        assert_eq!(decide_in(&store, &ws), Decision::Trusted);
        assert_eq!(decide_in(&store, &sub.join("f.rs")), Decision::Trusted, "a file below a trusted folder");
        assert_eq!(decide_in(&store, &sub.join("new/not_yet.rs")), Decision::Trusted, "a path that does not exist yet");
        assert_eq!(decide_in(&store, &other), Decision::Undecided);
        record_to(&store, &sub, false).unwrap();
        assert_eq!(decide_in(&store, &sub.join("f.rs")), Decision::Untrusted, "nearest record wins");
        assert_eq!(decide_in(&store, &ws), Decision::Trusted);
        // Replace the trusted folder: same path, new identity.
        std::fs::rename(&ws, base.join("moved")).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        assert_eq!(decide_in(&store, &ws), Decision::Undecided, "identity mismatch");
        // Symlinked path to a trusted folder decides by the canonical folder.
        record_to(&store, &ws, true).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&ws, base.join("alias")).unwrap();
            assert_eq!(decide_in(&store, &base.join("alias")), Decision::Trusted);
        }
        // Legacy (path-only) entries: untrusted applies, trusted is undecided.
        std::fs::write(&store, json!({ "trusted": [ws.to_string_lossy()], "untrusted": [other.to_string_lossy()] }).to_string()).unwrap();
        assert_eq!(decide_in(&store, &ws), Decision::Undecided);
        assert_eq!(decide_in(&store, &other), Decision::Untrusted);
    }

    /// An opened folder needs its own record; loose files
    /// inherit from the nearest record; a root containing an untrusted folder is reported;
    /// trusting `/`, short paths and protected folders is refused (and such records are
    /// ignored); a replaced folder (same path, maybe same inode) is undecided.
    #[test]
    fn opened_folders_need_their_own_record_and_dangerous_roots_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let base = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let store = base.join("trust.json");
        let (parent, ws, evil) = (base.join("parent"), base.join("parent/ws"), base.join("parent/evil"));
        for p in [&ws, &evil] {
            std::fs::create_dir_all(p).unwrap();
        }
        record_to(&store, &parent, true).unwrap();
        assert_eq!(decide_open_folder_in(&store, &ws), Decision::Undecided, "no inheritance for an opened folder");
        assert_eq!(decide_open_folder_in(&store, &parent), Decision::Trusted);
        assert_eq!(decide_in(&store, &ws.join("main.rs")), Decision::Trusted, "a loose file inherits");
        // A root containing a folder recorded untrusted.
        assert_eq!(untrusted_inside_in(&store, &parent), None);
        record_to(&store, &evil, false).unwrap();
        assert_eq!(untrusted_inside_in(&store, &parent), Some(evil.clone()));
        assert_eq!(untrusted_inside_in(&store, &ws), None);
        assert_eq!(untrusted_inside_in(&store, &evil), None, "the folder itself is decided by its own record");
        // Refused roots.
        let refused: &[&str] = if cfg!(windows) { &["C:\\", "C:\\tmp", "C:\\Windows\\System32", "C:\\Users"] } else { &["/", "/tmp", "/usr/lib", "/etc/x/y"] };
        for p in refused.iter().map(Path::new) {
            assert!(trust_refusal(p).is_some(), "{p:?}");
            assert_eq!(record_to(&store, p, true).unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        }
        if let Some(h) = dirs::home_dir() {
            assert!(trust_refusal(&h).is_some());
            if let Some(parent_of_home) = h.parent() {
                assert!(trust_refusal(parent_of_home).is_some());
            }
        }
        assert!(trust_refusal(&ws).is_none());
        // Untrusting a protected folder is allowed.
        record_to(&store, Path::new("/usr/lib"), false).unwrap();
        // A hand-written trusted record for "/" is ignored by the decision function.
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        let root_id = identity_full(Path::new("/")).unwrap();
        v["trusted"].as_array_mut().unwrap().push(json!({ "path": "/", "dev": root_id.dev, "ino": root_id.ino }));
        std::fs::write(&store, v.to_string()).unwrap();
        let loose = base.join("elsewhere");
        std::fs::create_dir_all(&loose).unwrap();
        assert_eq!(decide_in(&store, &loose), Decision::Undecided, "a trusted '/' record never applies");
        // Delete and recreate the trusted folder at the same path.
        let proj = base.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        record_to(&store, &proj, true).unwrap();
        let before = identity_full(&proj).unwrap();
        assert_eq!(decide_open_folder_in(&store, &proj), Decision::Trusted);
        std::fs::remove_dir(&proj).unwrap();
        std::fs::create_dir(&proj).unwrap();
        let after = identity_full(&proj).unwrap();
        if before.btime.is_some() || before.ino != after.ino {
            assert_eq!(decide_open_folder_in(&store, &proj), Decision::Undecided, "replaced folder: {before:?} -> {after:?}");
        }
        // A trusted record without btime (older file) matches on device + inode only where
        // the filesystem reports no birth time; where it does, the folder is asked about again.
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        for r in v["trusted"].as_array_mut().unwrap() {
            if r["path"] == json!(proj.to_string_lossy()) {
                r["ino"] = json!(after.ino);
                r["dev"] = json!(after.dev);
                r.as_object_mut().unwrap().remove("btime");
            }
        }
        std::fs::write(&store, v.to_string()).unwrap();
        let expect = if after.btime.is_some() { Decision::Undecided } else { Decision::Trusted };
        assert_eq!(decide_open_folder_in(&store, &proj), expect);
        // forget_to removes a record.
        forget_to(&store, &proj.to_string_lossy()).unwrap();
        assert_eq!(decide_open_folder_in(&store, &proj), Decision::Undecided);
    }

    /// A trusted record without a birth time must not survive on a filesystem
    /// that now reports one (inode reuse); an untrusted record stays untrusted.
    #[test]
    fn trusted_record_without_birth_time_is_undecided_when_the_folder_has_one() {
        let rec = Identity { dev: 1, ino: 2, btime: None };
        let with = |b| Identity { dev: 1, ino: 2, btime: b };
        assert!(rec.matches_trusted(&with(None)), "no birth time anywhere: device + inode");
        assert!(!rec.matches_trusted(&with(Some(5))), "folder now reports a birth time");
        assert!(!rec.matches_trusted(&Identity { dev: 1, ino: 3, btime: None }));
        let full = Identity { dev: 1, ino: 2, btime: Some(5) };
        assert!(full.matches_trusted(&with(Some(5))));
        assert!(!full.matches_trusted(&with(Some(6))));
        assert!(!full.matches_trusted(&with(None)));
        // Untrusted records keep the lenient rule (the folder stays untrusted).
        assert!(rec.matches(&with(Some(5))));
        // End to end on this filesystem: strip the birth time from a stored record.
        let d = tempfile::tempdir().unwrap();
        let base = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let (store, proj) = (base.join("trust.json"), base.join("proj"));
        std::fs::create_dir_all(&proj).unwrap();
        record_to(&store, &proj, true).unwrap();
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
        v["trusted"][0].as_object_mut().unwrap().remove("btime");
        std::fs::write(&store, v.to_string()).unwrap();
        let reports = identity_full(&proj).unwrap().btime.is_some();
        assert_eq!(decide_open_folder_in(&store, &proj), if reports { Decision::Undecided } else { Decision::Trusted });
    }

    /// Broad roots are refused, subfolders and ordinary projects are not.
    #[test]
    fn broad_roots_are_refused() {
        let mounts = vec![PathBuf::from("/"), PathBuf::from("/mnt/c"), PathBuf::from("/srv/share/data"), PathBuf::from("/work/proj/vol")];
        // (path, wsl, refused)
        let table: &[(&str, bool, bool)] = &[
            ("/mnt/c", false, true),
            ("/mnt/d", true, true),
            ("/mnt/c/Users", true, true),
            ("/mnt/c/Users/alice", true, true),
            ("/mnt/c/users/alice", true, true),
            ("/mnt/c/Users/alice/proj", true, false),
            ("/mnt/c/Users/alice", false, false),
            ("/mnt/c/dev/proj", true, false),
            ("/media/alice", false, true),
            ("/media/alice/usb", false, false),
            ("/run/media/alice", false, true),
            ("/home/bob", false, true),
            ("/home/bob/proj", false, false),
            ("/work/proj/vol", false, true),
            ("/work/proj", false, true),
            ("/work/proj/other", false, false),
            ("/work", false, true),
            ("/srv/share", false, true),
            ("/data/proj", false, false),
        ];
        for (p, wsl, refused) in table {
            assert_eq!(broad_root(Path::new(p), *wsl, &mounts).is_some(), *refused, "{p} wsl={wsl}");
        }
        // The public check agrees for the shapes that do not depend on this machine.
        // (Unix only: on Windows `/mnt/c` is the ordinary folder `C:\mnt\c`.)
        for p in ["/mnt/c", "/mnt/anything", "/media/x", "/home/someoneelse"].into_iter().filter(|_| cfg!(unix)) {
            assert!(trust_refusal(Path::new(p)).is_some(), "{p}");
        }
        // The device check: another file system's root is a mount point.
        if Path::new("/proc/self").exists() {
            assert!(is_mount_point(Path::new("/proc")));
        }
        let d = tempfile::tempdir().unwrap();
        assert!(!is_mount_point(d.path()));
        // mountinfo unescaping.
        assert!(mount_points().iter().all(|m| m.is_absolute()));
    }

    /// Windows rule 5 on a fake machine (pure; runs on every platform).
    #[test]
    fn windows_broad_roots_are_refused() {
        let env = WinEnv {
            system_root: r"C:\Windows".into(),
            program_files: vec![r"C:\Program Files".into(), r"C:\Program Files (x86)".into()],
            program_data: r"C:\ProgramData".into(),
        };
        let table: &[(&str, bool)] = &[
            (r"C:\", true),
            (r"D:\", true),
            (r"Z:\", true),
            (r"C:\dev", true),
            (r"C:\dev\proj", false),
            (r"C:\Users", true),
            (r"c:\users", true),
            (r"D:\Users\alice", true),
            (r"C:\Users\Alice", true),
            (r"C:\Users\Public", true),
            (r"C:\Users\alice\src", false),
            (r"C:\Users\alice\src\proj", false),
            (r"C:\Windows", true),
            (r"C:\WINDOWS\System32", true),
            (r"C:\Program Files\Git", true),
            (r"C:\Program Files (x86)\x\y", true),
            (r"C:\ProgramData\chocolatey\lib", true),
            (r"C:\$Recycle.Bin\S-1-5-21", true),
            (r"E:\System Volume Information\x", true),
            (r"\\?\C:\Windows\x", true),
            (r"\\server", true),
            (r"\\server\share", true),
            (r"\\server\share\team", true),
            (r"\\server\share\team\proj", false),
            (r"\\?\UNC\server\share", true),
            (r"\\.\C:\proj\x", true),
            (r"\\?\GLOBALROOT\Device\HarddiskVolume1\x\y", true),
            (r"relative\proj", true),
            (r"\\wsl$\Ubuntu", true),
            (r"\\wsl.localhost\Ubuntu\home", true),
            (r"\\wsl.localhost\Ubuntu\home\me", true),
            (r"\\wsl$\Ubuntu\home\me\proj", false),
            (r"\\wsl$\Ubuntu\etc\x", true),
            (r"\\wsl$\Ubuntu\mnt\c", true),
            (r"\\wsl$\Ubuntu\var\tmp\x", false),
        ];
        for (p, refused) in table {
            assert_eq!(windows_broad_root(p, &env).is_some(), *refused, "{p}: {:?}", windows_broad_root(p, &env));
        }
    }

    #[test]
    fn download_style_folders_get_a_warning_not_a_refusal() {
        let d = tempfile::tempdir().unwrap();
        let base = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let dl = base.join("Downloads");
        std::fs::create_dir_all(dl.join("proj")).unwrap();
        let special = [(dl.clone(), "Downloads")];
        let note = broad_folder_note_in(&dl, &special).expect("the Downloads folder itself warns");
        assert!(note.contains("Downloads"));
        assert_eq!(broad_folder_note_in(&dl.join("proj"), &special), None, "a subfolder is an ordinary project");
        assert!(trust_refusal(&dl).is_none(), "a warning, not a refusal");
        assert_eq!(broad_folder_note_in(&base, &special), None);
    }

    /// The trust prompt is one sentence, the full text behind Learn more,
    /// the safety notes on their own lines; Trust Folder stays irreversible, Don't Trust
    /// the default.
    #[test]
    fn trust_prompt_is_one_sentence_with_learn_more_and_notes() {
        let d = tempfile::tempdir().unwrap();
        let root = ferrum_platform::paths::canonicalize(d.path()).unwrap().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        let m = trust_modal(&root);
        assert_eq!(
            m.detail,
            "If you trust 'proj', Ferrum runs its language servers, Git hooks, workspace settings and agent configuration. In Restricted Mode none of these run."
        );
        let more = m.learn_more.as_deref().unwrap();
        assert!(more.starts_with("'proj' may hold code or settings that run programs."), "{more}");
        assert!(more.contains("a parent folder you trusted does not trust it"));
        let expected: Vec<String> = broad_folder_note(&root).into_iter().chain(weak_identity_note(&root).map(str::to_string)).collect();
        assert_eq!(m.notes, expected);
        assert_eq!(m.buttons, ["Trust Folder", "Don't Trust"]);
        assert!(m.is_irreversible(0));
        assert_eq!(m.default, 1);
        assert_eq!(m.toggle_slot(), Some(2), "Learn more is in the Tab order");
    }

    #[test]
    fn restricted_keys() {
        for k in [
            "ferrum.lsp.servers",
            "ferrum.lsp.enabled",
            "ferrum.lsp.servers.rust.limits.memoryLimitMB",
            "ferrum.languageServer.memoryLimitMB",
            "ferrum.languageServer.memoryWarningMB",
            "ferrum.languageServer.maxMemoryRestarts",
            "ferrum.languageServer.idleShutdownMinutes",
            "ferrum.languageServer.cpuRunawayWarning",
            "terminal.integrated.shell.linux",
            "terminal.integrated.shellArgs.linux",
            "terminal.integrated.env.linux",
            "terminal.integrated.cwd",
            "terminal.integrated.scrollback",
            "files.enableTrash",
            "explorer.confirmDelete",
            "editor.formatOnSave",
            "git.path",
            "python.defaultInterpreterPath",
            "foo.server.command",
            "ferrum.routines.codexCloud.enabled",
            "ferrum.routines.claudeCloud.enabled",
        ] {
            assert!(is_restricted_key(k), "{k}");
        }
        for k in ["editor.tabSize", "files.exclude", "workbench.colorTheme", "files.trimTrailingWhitespace", "editor.fontSize"] {
            assert!(!is_restricted_key(k), "{k}");
        }
    }

    #[test]
    fn remote_folders_follow_the_linux_rules() {
        let refused = |p: &str| remote_refusal(p, Some("/home/me"), false, false).is_some();
        for p in ["/", "/home", "/home/me", "/home/other", "/mnt", "/mnt/c", "/mnt/c/Users", "/mnt/c/Users/me", "/media/usb", "/run/media/me/x", "/etc/x", "/usr/local/src", "/root/x", "/tmp", "/srv/x", "/home/me/.config", "/home/me/.local", "/home/me/.ferrum-server"] {
            assert!(refused(p), "{p} must never be trusted");
        }
        for p in ["/home/me/proj", "/home/me/src/app", "/mnt/c/Users/me/proj", "/mnt/d/work/repo", "/var/tmp/x/y", "/tmp/x/y"] {
            assert!(!refused(p), "{p} can be trusted");
        }
        assert!(remote_refusal("/data/proj", None, true, false).unwrap().contains("mount point"));
        assert!(remote_refusal("/data/proj", None, false, true).unwrap().contains("contains a mount point"));
        assert_eq!(split_remote_key("wsl+Ubuntu-24.04:/home/me/p"), Some(("wsl+Ubuntu-24.04", "/home/me/p")));
        assert_eq!(split_remote_key("test+x:/a/b"), Some(("test+x", "/a/b")));
        assert_eq!(split_remote_key("/home/me/p"), None);
        assert_eq!(split_remote_key("C:\\x"), None);
        assert_eq!(split_remote_key("wsl+bad name:/x"), None);
    }

    /// A folder opened through `\\wsl.localhost\Ubuntu\...` as a Windows folder was
    /// \"restricted\" again: through the WSL share Windows reports the Linux directory's
    /// change time as its "creation time" (measured: 1796115794 for a folder whose Linux
    /// birth time is 1784293378 and whose mtime/ctime is 1796115794), so it changes whenever
    /// an entry is added to the folder. It is not a birth time there and is not recorded.
    #[test]
    fn a_wsl_share_reports_no_usable_birth_time() {
        for p in [r"\\wsl.localhost\Ubuntu\home\me\proj", r"\\wsl$\Ubuntu\home\me\proj", r"\\?\UNC\wsl.localhost\Ubuntu\home\me\proj", "//wsl.localhost/Ubuntu/home/me/proj"] {
            assert!(!birth_time_usable(Path::new(p)), "{p}");
        }
        for p in [r"C:\Users\me\proj", "/home/me/proj", r"\\server\share\proj"] {
            assert!(birth_time_usable(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn remote_decisions_are_keyed_with_the_server_identity() {
        let d = tempfile::tempdir().unwrap();
        let store = d.path().join("trust.json");
        let key = "wsl+Ubuntu:/home/me/proj";
        let id = Identity { dev: 7, ino: 42, btime: Some(123) };
        assert_eq!(decide_key_in(&store, key, Some(id)), Decision::Undecided);
        record_key_to(&store, key, Some(id), true, None).unwrap();
        assert_eq!(decide_key_in(&store, key, Some(id)), Decision::Trusted);
        // Replaced folder (same inode, new birth time) or another distro: undecided.
        assert_eq!(decide_key_in(&store, key, Some(Identity { btime: Some(124), ..id })), Decision::Undecided);
        assert_eq!(decide_key_in(&store, "wsl+Debian:/home/me/proj", Some(id)), Decision::Undecided);
        // A refused root is never recorded trusted, and a hand-written record is ignored.
        assert!(record_key_to(&store, "wsl+Ubuntu:/home/me", Some(id), true, remote_refusal("/home/me", Some("/home/me"), false, false)).is_err());
        let t = std::fs::read_to_string(&store).unwrap().replace("/home/me/proj", "/home");
        std::fs::write(&store, t).unwrap();
        assert_eq!(decide_key_in(&store, "wsl+Ubuntu:/home", Some(id)), Decision::Undecided);
        // A local path never reads a remote record and vice versa.
        record_key_to(&store, key, Some(id), false, None).unwrap();
        assert_eq!(decide_key_in(&store, key, Some(id)), Decision::Untrusted);
        assert_eq!(decide_in(&store, Path::new("/home/me/proj")), Decision::Undecided);
    }
}

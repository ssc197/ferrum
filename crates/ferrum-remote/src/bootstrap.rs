//! Finding a distro and installing a matching `ferrum-server` in it (library only: no UI).
//!
//! Layout inside the distro: `<root>/<build id>/ferrum-server`, `<root>` defaulting to
//! `$HOME/.ferrum-server` (injectable, so tests never touch the real one). The build id is
//! `<version>-<first 16 hex digits of the binary's SHA-256>`: a different binary is a
//! different directory, so "installed" means "this exact binary is there".
//!
//! Installation streams the binary over `wsl.exe`'s stdin into a FIXED shell script that
//! takes every value as a positional parameter (nothing the client sends is ever part of
//! the script text): it writes a temp file, checks size and SHA-256, `chmod 0755`, renames
//! it into place atomically and removes other versions (only directories that look like
//! build ids and contain a `ferrum-server`).

use crate::sha256::sha256_hex;
use std::io::{Read, Write};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistroInfo {
    pub name: String,
    /// "Running", "Stopped", "Installing", ... as printed by `wsl.exe -l -v`.
    pub state: String,
    /// 1 or 2.
    pub version: u8,
    pub default: bool,
}

/// `wsl.exe` writes UTF-16LE (with or without BOM) to a pipe; older builds and some
/// subcommands write UTF-8. Decode either.
pub fn decode_wsl_output(raw: &[u8]) -> String {
    let b = raw.strip_prefix(&[0xFF, 0xFE]).unwrap_or(raw);
    let looks_utf16 = b.len() >= 2 && b.len().is_multiple_of(2) && {
        let odd_zeros = b.iter().skip(1).step_by(2).filter(|&&c| c == 0).count();
        odd_zeros * 2 >= b.len() / 2
    };
    if raw.starts_with(&[0xFF, 0xFE]) || looks_utf16 {
        let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        String::from_utf16_lossy(&units).replace('\0', "")
    } else {
        String::from_utf8_lossy(raw).into_owned()
    }
}

/// Parse `wsl.exe -l -v`:
/// ```text
///   NAME            STATE           VERSION
/// * Ubuntu-24.04    Running         2
///   Debian          Stopped         1
/// ```
pub fn parse_wsl_list_verbose(raw: &[u8]) -> Vec<DistroInfo> {
    let text = decode_wsl_output(raw);
    let mut out = Vec::new();
    for line in text.lines().skip_while(|l| !l.to_ascii_uppercase().contains("NAME")).skip(1) {
        let line = line.trim_end_matches('\r');
        let default = line.trim_start().starts_with('*');
        let rest = line.trim_start().trim_start_matches('*').trim();
        if rest.is_empty() {
            continue;
        }
        let parts: Vec<&str> = rest.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let version = parts[parts.len() - 1].parse::<u8>().unwrap_or(0);
        let state = parts[parts.len() - 2].to_string();
        // Names cannot contain spaces in practice; join defensively.
        let name = parts[..parts.len() - 2].join(" ");
        out.push(DistroInfo { name, state, version, default });
    }
    out
}

/// Runs a command inside a distro. The real one is [`WslExe`]; tests use [`LocalRunner`]
/// (the command runs on this Linux machine, standing in for "inside the distro").
pub trait WslRunner {
    fn run(&self, distro: &str, argv: &[&str], stdin: Option<&[u8]>, timeout: Duration) -> std::io::Result<Output>;
    /// Raw `wsl.exe -l -v` output.
    fn list_verbose(&self) -> std::io::Result<Vec<u8>>;
}

pub(crate) fn run_with_timeout(mut cmd: Command, stdin: Option<&[u8]>, timeout: Duration) -> std::io::Result<Output> {
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    ferrum_platform::process::harden(&mut cmd);
    let mut child = cmd.spawn()?;
    let writer = match (stdin, child.stdin.take()) {
        (Some(data), Some(mut si)) => {
            let data = data.to_vec();
            Some(std::thread::spawn(move || {
                let r = si.write_all(&data);
                drop(si);
                r
            }))
        }
        _ => None,
    };
    let mut so = child.stdout.take();
    let mut se = child.stderr.take();
    let out_t = std::thread::spawn(move || {
        let mut v = Vec::new();
        if let Some(s) = so.as_mut() {
            let _ = s.read_to_end(&mut v);
        }
        v
    });
    let err_t = std::thread::spawn(move || {
        let mut v = Vec::new();
        if let Some(s) = se.as_mut() {
            let _ = s.read_to_end(&mut v);
        }
        v
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if let Some(w) = writer {
        let _ = w.join();
    }
    Ok(Output { status, stdout: out_t.join().unwrap_or_default(), stderr: err_t.join().unwrap_or_default() })
}

/// Run `cmd` with stdin from `/dev/null` and stdout / stderr into private temp files (not
/// pipes: a process it leaves behind, such as an ssh control master, must not keep a pipe we
/// read to EOF open), waiting for its exit at most `timeout`.
pub(crate) fn run_to_files(cmd: &mut Command, timeout: Duration) -> std::io::Result<Output> {
    let dir = std::env::temp_dir();
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let po = dir.join(format!("ferrum-run-{}-{n}.out", std::process::id()));
    let pe = dir.join(format!("ferrum-run-{}-{n}.err", std::process::id()));
    let fo = ferrum_platform::private::create_new_private(&po)?;
    let fe = match ferrum_platform::private::create_new_private(&pe) {
        Ok(f) => f,
        Err(e) => {
            let _ = std::fs::remove_file(&po);
            return Err(e);
        }
    };
    cmd.stdin(Stdio::null()).stdout(fo).stderr(fe);
    ferrum_platform::process::harden(cmd);
    let res = (|| {
        let mut child = cmd.spawn()?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(st) = child.try_wait()? {
                return Ok(st);
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timed out"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })();
    let stdout = std::fs::read(&po).unwrap_or_default();
    let stderr = std::fs::read(&pe).unwrap_or_default();
    let _ = std::fs::remove_file(&po);
    let _ = std::fs::remove_file(&pe);
    Ok(Output { status: res?, stdout, stderr })
}

/// `%SystemRoot%\System32\wsl.exe -d <distro> -e <argv...>` (Windows).
pub struct WslExe;

impl WslRunner for WslExe {
    fn run(&self, distro: &str, argv: &[&str], stdin: Option<&[u8]>, timeout: Duration) -> std::io::Result<Output> {
        let mut c = Command::new(crate::conn::wsl_exe());
        let mut args: Vec<&str> = vec!["-d", distro, "-e"];
        args.extend_from_slice(argv);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            for a in &args {
                c.raw_arg(ferrum_platform::quote::msvcrt_arg(a));
            }
        }
        #[cfg(not(windows))]
        c.args(&args);
        run_with_timeout(c, stdin, timeout)
    }

    fn list_verbose(&self) -> std::io::Result<Vec<u8>> {
        let mut c = Command::new(crate::conn::wsl_exe());
        c.args(["-l", "-v"]);
        let o = run_with_timeout(c, None, Duration::from_secs(30))?;
        Ok(o.stdout)
    }
}

/// Runs `argv` directly on this (Linux) machine; `list_verbose` reports one distro.
pub struct LocalRunner {
    pub env: Vec<(String, String)>,
}

impl WslRunner for LocalRunner {
    fn run(&self, _distro: &str, argv: &[&str], stdin: Option<&[u8]>, timeout: Duration) -> std::io::Result<Output> {
        let mut c = Command::new(argv[0]);
        c.args(&argv[1..]);
        for (k, v) in &self.env {
            c.env(k, v);
        }
        run_with_timeout(c, stdin, timeout)
    }

    fn list_verbose(&self) -> std::io::Result<Vec<u8>> {
        let text = "  NAME      STATE           VERSION\r\n* Local     Running         2\r\n";
        Ok(text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect())
    }
}

/// Facts about the distro relevant to installing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// `uname -s`: `Linux`, `Darwin`, ... (empty from an older probe).
    pub os: String,
    /// `uname -m`: `x86_64`, `aarch64`, ...
    pub arch: String,
    pub home: String,
    /// "glibc" or "musl" (by the dynamic loader present).
    pub libc: String,
    /// The binary of this build id is present: (size, sha256 if `sha256sum` exists).
    pub installed: Option<(u64, Option<String>)>,
    /// The resolved install root.
    pub root: String,
}

/// ELF facts of a server binary: architecture name (as `uname -m`) and whether it needs a
/// dynamic loader (glibc build) or is static (musl build).
pub fn elf_info(bin: &[u8]) -> Option<(&'static str, bool)> {
    if bin.len() < 64 || &bin[..4] != b"\x7fELF" || bin[4] != 2 || bin[5] != 1 {
        return None;
    }
    let machine = u16::from_le_bytes([bin[18], bin[19]]);
    let arch = match machine {
        0x3E => "x86_64",
        0xB7 => "aarch64",
        _ => "unknown",
    };
    let phoff = u64::from_le_bytes(bin[32..40].try_into().ok()?) as usize;
    let phentsize = u16::from_le_bytes([bin[54], bin[55]]) as usize;
    let phnum = u16::from_le_bytes([bin[56], bin[57]]) as usize;
    let mut dynamic = false;
    for i in 0..phnum {
        let off = phoff.checked_add(i.checked_mul(phentsize)?)?;
        let t = bin.get(off..off + 4)?;
        if u32::from_le_bytes([t[0], t[1], t[2], t[3]]) == 3 {
            dynamic = true; // PT_INTERP
        }
    }
    Some((arch, dynamic))
}

/// `<version>-<16 hex of sha256>`.
pub fn build_id(version: &str, bin: &[u8]) -> String {
    format!("{version}-{}", &sha256_hex(bin)[..16])
}

/// The same build id from a SHA-256 the caller already knows (64 hex digits, any case): the
/// directory name a host holds the server under, without the server's bytes at hand.
pub fn build_id_from_hash(version: &str, sha256_hex: &str) -> String {
    format!("{version}-{}", sha256_hex.chars().take(16).collect::<String>().to_ascii_lowercase())
}

/// The SHA-256 of the file `$1`, empty when the host has no hashing tool at all: the one chain
/// both the probe and the install script use (`sha256sum`, `shasum -a 256`, `openssl dgst`).
macro_rules! h256_fn {
    () => {
        r#"h256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  elif command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | cut -d' ' -f1
  elif command -v openssl >/dev/null 2>&1; then openssl dgst -sha256 -r "$1" | cut -d' ' -f1
  fi
}
"#
    };
}

const PROBE_SCRIPT: &str = concat!(
    "set -u\n",
    h256_fn!(),
    r#"root="${1:-}"; build="$2"
[ -n "$root" ] || root="$HOME/.ferrum-server"
printf 'root=%s\n' "$root"
printf 'os=%s\n' "$(uname -s)"
printf 'arch=%s\n' "$(uname -m)"
printf 'home=%s\n' "$HOME"
if ls /lib/ld-musl-* >/dev/null 2>&1; then printf 'libc=musl\n'; else printf 'libc=glibc\n'; fi
f="$root/$build/ferrum-server"
if [ -f "$f" ] && [ -x "$f" ]; then
  printf 'installed=1\n'
  printf 'size=%s\n' "$(wc -c < "$f" | tr -d ' ')"
  h=$(h256 "$f"); if [ -n "$h" ]; then printf 'sha256=%s\n' "$h"; fi
else
  printf 'installed=0\n'
fi
"#
);

const INSTALL_SCRIPT: &str = concat!(
    "set -eu\n",
    h256_fn!(),
    r#"root="${1:-}"; build="$2"; size="$3"; hash="$4"
[ -n "$root" ] || root="$HOME/.ferrum-server"
case "$root" in /*) ;; *) echo "install root must be absolute" >&2; exit 2;; esac
[ "$root" != "/" ] || { echo "refusing / as install root" >&2; exit 2; }
case "$build" in ''|*[!A-Za-z0-9._-]*) echo "bad build id" >&2; exit 2;; esac
d="$root/$build"
mkdir -p "$d"
t="$d/.ferrum-server.tmp.$$"
trap 'rm -f "$t"' EXIT
cat > "$t"
got=$(wc -c < "$t" | tr -d ' ')
[ "$got" = "$size" ] || { echo "size mismatch: got $got, expected $size" >&2; exit 3; }
h=$(h256 "$t")
if [ -n "$h" ]; then
  [ "$h" = "$hash" ] || { echo "hash mismatch" >&2; exit 4; }
  echo "verified=sha256"
else
  echo "verified=size"
fi
chmod 0755 "$t"
mv -f "$t" "$d/ferrum-server"
trap - EXIT
for v in "$root"/*; do
  [ -d "$v" ] || continue
  [ "$v" = "$d" ] && continue
  b=$(basename "$v")
  [ "$b" != bin ] || continue
  case "$b" in *[!A-Za-z0-9._-]*) continue;; esac
  [ -f "$v/ferrum-server" ] || continue
  rm -rf "$v"
done
echo "installed=$d/ferrum-server"
"#
);

/// The `ferrum` launcher installed as `<root>/bin/ferrum` ([`Installer::install_launcher`]):
/// `ferrum [--wait] [PATH...]` from a WSL shell opens the paths (default `.`) in the
/// Windows app as `ferrum.exe --remote wsl+$WSL_DISTRO_NAME <absolute Linux path>...`.
/// The Linux path of `ferrum.exe` is read from `ferrum-exe` next to the script. Without
/// `--wait` the app is started detached from the terminal (own session, stdin from
/// `/dev/null`) and the shell returns at once.
const LAUNCHER_SCRIPT: &str = r#"#!/bin/sh
# ferrum: open folders and files of this WSL distribution in Ferrum (Windows).
# Installed by Ferrum next to its server; see `ferrum --help`. Ferrum never edits shell rc
# files: add this directory to PATH yourself.
set -u

usage() {
  cat <<'USAGE'
usage: ferrum [--wait] [--] [PATH...]
Open PATH (default: the current directory) in Ferrum, connected to this WSL distribution.
  -w, --wait   wait until Ferrum exits (default: return at once)
  -h, --help   show this help
USAGE
}

nl='
'
wait=0
n=$#
i=0
opts=1
while [ "$i" -lt "$n" ]; do
  a=$1
  shift
  i=$((i + 1))
  if [ "$opts" = 1 ]; then
    case "$a" in
      -w|--wait) wait=1; continue;;
      -h|--help) usage; exit 0;;
      --) opts=0; continue;;
      -?*) printf 'ferrum: unknown option %s\n' "$a" >&2; usage >&2; exit 2;;
    esac
  fi
  set -- "$@" "$a"
done
[ "$#" -gt 0 ] || set -- .

if [ -z "${WSL_DISTRO_NAME:-}" ]; then
  echo "ferrum: not running inside WSL (WSL_DISTRO_NAME is not set)" >&2
  exit 1
fi

case "$0" in
  */*) here=${0%/*};;
  *) here=$(command -v -- "$0" 2>/dev/null || true); here=${here%/*};;
esac
[ -n "$here" ] || here=.
exe_file="$here/ferrum-exe"
if [ ! -f "$exe_file" ]; then
  printf 'ferrum: %s is missing: connect to this distribution from Ferrum once to set up the launcher\n' "$exe_file" >&2
  exit 1
fi
exe=
IFS= read -r exe < "$exe_file" || [ -n "$exe" ] || true
if [ -z "$exe" ] || [ ! -x "$exe" ]; then
  printf 'ferrum: Ferrum was not found at "%s": connect to this distribution from Ferrum once to update the launcher\n' "$exe" >&2
  exit 1
fi

# Absolute path of $1 (symlinks resolved where it exists), on stdout + "x" (so a trailing
# newline in a name survives command substitution).
abspath() {
  if command -v realpath >/dev/null 2>&1 && r=$(realpath -m -- "$1" 2>/dev/null && printf x); then
    printf '%s' "$r"
    return 0
  fi
  case "$1" in /*) p=$1;; *) p="$PWD/$1";; esac
  if [ -d "$p" ]; then
    (cd -P -- "$p" 2>/dev/null && pwd -P && printf x) && return 0
  fi
  d=$(dirname -- "$p" && printf x); d=${d%?x}
  b=$(basename -- "$p" && printf x); b=${b%?x}
  if [ -d "$d" ] && d=$(cd -P -- "$d" 2>/dev/null && pwd -P && printf x); then
    d=${d%?x}
    [ "$d" != / ] || d=
    printf '%s/%s\nx' "$d" "$b"
  else
    printf '%s\nx' "$p"
  fi
}

n=$#
i=0
while [ "$i" -lt "$n" ]; do
  a=$(abspath "$1")
  a=${a%x}
  a=${a%"$nl"}
  shift
  i=$((i + 1))
  set -- "$@" "$a"
done

remote="wsl+$WSL_DISTRO_NAME"
if [ "$wait" = 1 ]; then
  "$exe" --remote "$remote" "$@" < /dev/null
  exit $?
fi
if command -v setsid >/dev/null 2>&1; then
  setsid "$exe" --remote "$remote" "$@" < /dev/null > /dev/null 2>&1 &
elif command -v nohup >/dev/null 2>&1; then
  nohup "$exe" --remote "$remote" "$@" < /dev/null > /dev/null 2>&1 &
else
  "$exe" --remote "$remote" "$@" < /dev/null > /dev/null 2>&1 &
fi
exit 0
"#;

/// Installs the launcher (stdin) and the `ferrum-exe` data file. Every value is a
/// positional parameter: `$1` root (empty = `$HOME/.ferrum-server`), `$2` the Linux path of
/// `ferrum.exe`, `$3` the launcher's size. Never touches a shell rc file.
const LAUNCHER_INSTALL_SCRIPT: &str = r#"set -eu
root="${1:-}"; exe="$2"; size="$3"
[ -n "$root" ] || root="$HOME/.ferrum-server"
case "$root" in /*) ;; *) echo "install root must be absolute" >&2; exit 2;; esac
[ "$root" != "/" ] || { echo "refusing / as install root" >&2; exit 2; }
case "$exe" in /*) ;; *) echo "the path of ferrum.exe must be absolute" >&2; exit 2;; esac
nl='
'
case "$exe" in *"$nl"*) echo "bad path of ferrum.exe" >&2; exit 2;; esac
d="$root/bin"
mkdir -p "$d"
t="$d/.ferrum.tmp.$$"
e="$d/.ferrum-exe.tmp.$$"
trap 'rm -f "$t" "$e"' EXIT
cat > "$t"
got=$(wc -c < "$t" | tr -d ' ')
[ "$got" = "$size" ] || { echo "size mismatch: got $got, expected $size" >&2; exit 3; }
printf '%s\n' "$exe" > "$e"
chmod 0755 "$t"
chmod 0644 "$e"
mv -f "$e" "$d/ferrum-exe"
mv -f "$t" "$d/ferrum"
trap - EXIT
echo "installed=$d/ferrum"
"#;

/// The text of the `ferrum` launcher script (POSIX sh) that
/// [`Installer::install_launcher`] installs as `<root>/bin/ferrum`.
pub fn launcher_script() -> &'static str {
    LAUNCHER_SCRIPT
}

/// The one-line hint the app shows after installing the launcher (Ferrum never edits shell
/// rc files). `root` is the install root as [`Probe::root`] reports it (empty: the default
/// `$HOME/.ferrum-server`); the suggested command is quoted for `sh` whatever it contains.
pub fn launcher_path_hint(root: &str) -> String {
    let root = root.trim_end_matches('/');
    let bin = if root.is_empty() { "$HOME/.ferrum-server/bin".to_string() } else { format!("{root}/bin") };
    // Inside "...": `$HOME` stays a variable only in the default spelling.
    let in_dq = if root.is_empty() {
        bin.clone()
    } else {
        bin.chars().fold(String::new(), |mut s, c| {
            if matches!(c, '"' | '$' | '`' | '\\') {
                s.push('\\');
            }
            s.push(c);
            s
        })
    };
    let line = format!("export PATH=\"{in_dq}:$PATH\"").replace('\'', r"'\''");
    format!("To open folders from a WSL shell with `ferrum .`, add {bin} to your PATH, for example: echo '{line}' >> ~/.profile")
}

/// Does the host hold exactly the `len`-byte server whose SHA-256 is `hash` (the client has the
/// bytes)? Only when the host reported a hash and it is equal (any case); a host with no hashing
/// tool proves nothing, so the bytes are sent again.
pub fn installed_matches(p: &Probe, len: u64, hash: &str) -> bool {
    matches!(&p.installed, Some((size, Some(sum))) if *size == len && sum.eq_ignore_ascii_case(hash))
}

/// The outcome of [`Installer::ensure_detailed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// Absolute path of the server binary on the remote host.
    pub path: String,
    /// The binary was streamed over (false: this exact build was already there).
    pub uploaded: bool,
    /// How the remote side checked it: `sha256` / `size`.
    pub verified: Option<String>,
}

pub struct Installer<'a, R: WslRunner> {
    pub runner: &'a R,
    pub distro: String,
    /// `None`: `$HOME/.ferrum-server` inside the distro.
    pub root: Option<String>,
    pub timeout: Duration,
}

#[derive(Debug)]
pub enum InstallError {
    NotInstalledDistro(String),
    WrongArch { binary: String, distro: String },
    NeedsGlibc,
    Failed(String),
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InstallError::NotInstalledDistro(d) => write!(f, "there is no WSL distribution named {d}"),
            InstallError::WrongArch { binary, distro } => write!(f, "the server is built for {binary}, the distribution is {distro}"),
            InstallError::NeedsGlibc => write!(f, "this server build needs glibc; the distribution uses musl (use the static build)"),
            InstallError::Failed(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for InstallError {}

fn kv(out: &str, k: &str) -> Option<String> {
    out.lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('='))).map(|v| v.trim().to_string())
}

impl<'a, R: WslRunner> Installer<'a, R> {
    pub fn new(runner: &'a R, distro: &str) -> Self {
        Installer { runner, distro: distro.to_string(), root: None, timeout: Duration::from_secs(120) }
    }

    pub fn with_root(mut self, root: &str) -> Self {
        self.root = Some(root.to_string());
        self
    }

    /// The distros, the default one and their WSL versions.
    pub fn distros(&self) -> Result<Vec<DistroInfo>, InstallError> {
        let raw = self.runner.list_verbose().map_err(|e| InstallError::Failed(format!("wsl.exe -l -v: {e}")))?;
        Ok(parse_wsl_list_verbose(&raw))
    }

    pub fn probe(&self, build: &str) -> Result<Probe, InstallError> {
        let root = self.root.clone().unwrap_or_default();
        let o = self
            .runner
            .run(&self.distro, &["sh", "-c", PROBE_SCRIPT, "sh", &root, build], None, self.timeout)
            .map_err(|e| InstallError::Failed(format!("cannot run a command in {}: {e}", self.distro)))?;
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        if !o.status.success() || kv(&out, "arch").is_none() {
            let err = decode_wsl_output(&o.stderr);
            if err.contains("WSL_E_DISTRO_NOT_FOUND") || err.to_ascii_lowercase().contains("no distribution") {
                return Err(InstallError::NotInstalledDistro(self.distro.clone()));
            }
            return Err(InstallError::Failed(format!("probe failed ({}): {}", o.status, err.trim())));
        }
        let installed = (kv(&out, "installed").as_deref() == Some("1"))
            .then(|| (kv(&out, "size").and_then(|s| s.parse().ok()).unwrap_or(0), kv(&out, "sha256")));
        Ok(Probe {
            os: kv(&out, "os").unwrap_or_default(),
            arch: kv(&out, "arch").unwrap_or_default(),
            home: kv(&out, "home").unwrap_or_default(),
            libc: kv(&out, "libc").unwrap_or_default(),
            installed,
            root: kv(&out, "root").unwrap_or_default(),
        })
    }

    /// Make sure `bin` is installed; returns the absolute Linux path of the server binary.
    pub fn ensure(&self, version: &str, bin: &[u8]) -> Result<String, InstallError> {
        self.ensure_detailed(version, bin).map(|i| i.path)
    }

    /// [`Installer::ensure`] with what happened: uploaded or already there, and how the
    /// upload was verified on the remote side (`sha256`, or `size` where the host has no
    /// SHA-256 tool).
    pub fn ensure_detailed(&self, version: &str, bin: &[u8]) -> Result<Installed, InstallError> {
        let build = build_id(version, bin);
        let p = self.probe(&build)?;
        self.ensure_probed(version, bin, &p)
    }

    /// [`Installer::ensure_detailed`] with a probe the caller already made for this build.
    pub fn ensure_probed(&self, version: &str, bin: &[u8], p: &Probe) -> Result<Installed, InstallError> {
        let build = build_id(version, bin);
        let hash = sha256_hex(bin);
        let p = p.clone();
        if let Some((barch, dynamic)) = elf_info(bin) {
            if barch != p.arch {
                return Err(InstallError::WrongArch { binary: barch.into(), distro: p.arch });
            }
            if dynamic && p.libc == "musl" {
                return Err(InstallError::NeedsGlibc);
            }
        }
        let path = format!("{}/{build}/ferrum-server", p.root.trim_end_matches('/'));
        if installed_matches(&p, bin.len() as u64, &hash) {
            return Ok(Installed { path, uploaded: false, verified: Some("sha256".to_string()) });
        }
        let root = self.root.clone().unwrap_or_default();
        let size = bin.len().to_string();
        let o = self
            .runner
            .run(&self.distro, &["sh", "-c", INSTALL_SCRIPT, "sh", &root, &build, &size, &hash], Some(bin), self.timeout)
            .map_err(|e| InstallError::Failed(format!("install failed: {e}")))?;
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        if !o.status.success() {
            return Err(InstallError::Failed(format!("install failed ({}): {}", o.status, decode_wsl_output(&o.stderr).trim())));
        }
        match kv(&out, "installed") {
            Some(p) => Ok(Installed { path: p, uploaded: true, verified: kv(&out, "verified") }),
            None => Err(InstallError::Failed(format!("install script said: {out}"))),
        }
    }

    /// Install the `ferrum .` launcher ([`launcher_script`]) as `<root>/bin/ferrum` (mode
    /// 0755) and `<root>/bin/ferrum-exe` holding `windows_exe_linux_path`, the Linux path of
    /// the Windows `ferrum.exe` (e.g. `/mnt/c/Users/x/AppData/Local/Programs/Ferrum/ferrum.exe`,
    /// from `path::windows_to_wsl`). Atomic (temp file + rename), idempotent; never edits a
    /// shell rc file (show [`launcher_path_hint`] instead). Returns the launcher's path.
    pub fn install_launcher(&self, windows_exe_linux_path: &str) -> Result<String, InstallError> {
        if !windows_exe_linux_path.starts_with('/') || windows_exe_linux_path.contains(['\n', '\0']) {
            return Err(InstallError::Failed(format!("not an absolute Linux path: {windows_exe_linux_path:?}")));
        }
        let root = self.root.clone().unwrap_or_default();
        let script = LAUNCHER_SCRIPT.as_bytes();
        let size = script.len().to_string();
        let o = self
            .runner
            .run(&self.distro, &["sh", "-c", LAUNCHER_INSTALL_SCRIPT, "sh", &root, windows_exe_linux_path, &size], Some(script), self.timeout)
            .map_err(|e| InstallError::Failed(format!("launcher install failed: {e}")))?;
        let out = String::from_utf8_lossy(&o.stdout).into_owned();
        if !o.status.success() {
            return Err(InstallError::Failed(format!("launcher install failed ({}): {}", o.status, decode_wsl_output(&o.stderr).trim())));
        }
        kv(&out, "installed").ok_or_else(|| InstallError::Failed(format!("launcher install script said: {out}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(s: &str, bom: bool) -> Vec<u8> {
        let mut v: Vec<u8> = if bom { vec![0xFF, 0xFE] } else { vec![] };
        v.extend(s.encode_utf16().flat_map(|u| u.to_le_bytes()));
        v
    }

    #[test]
    fn wsl_list_parses_utf16_and_utf8() {
        let text = "  NAME                   STATE           VERSION\r\n* Ubuntu-24.04           Running         2\r\n  docker-desktop         Stopped         2\r\n  Legacy                 Stopped         1\r\n";
        for raw in [utf16(text, false), utf16(text, true), text.as_bytes().to_vec()] {
            let d = parse_wsl_list_verbose(&raw);
            assert_eq!(d.len(), 3, "{d:?}");
            assert_eq!(d[0], DistroInfo { name: "Ubuntu-24.04".into(), state: "Running".into(), version: 2, default: true });
            assert_eq!(d[2].version, 1);
            assert!(!d[1].default);
        }
        assert!(parse_wsl_list_verbose(&utf16("Windows Subsystem for Linux has no installed distributions.\r\n", false)).is_empty());
    }

    #[test]
    fn elf() {
        let me = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            let (arch, _dynamic) = elf_info(&me).unwrap();
            assert_eq!(arch, "x86_64");
        }
        assert_eq!(elf_info(b"MZ not elf"), None);
        assert!(build_id("0.1.0", b"x").starts_with("0.1.0-"));
    }

    #[test]
    fn build_id_from_hash_matches_build_id() {
        let bin = b"some server bytes";
        let hex = sha256_hex(bin);
        assert_eq!(build_id_from_hash("0.1.0", &hex), build_id("0.1.0", bin));
        assert_eq!(build_id_from_hash("0.1.0", &hex.to_ascii_uppercase()), build_id("0.1.0", bin), "case does not matter");
        assert_eq!(build_id_from_hash("0.1.0", &"ab".repeat(32)), format!("0.1.0-{}", "ab".repeat(8)));
    }

    #[test]
    fn a_copy_without_a_hash_is_not_trusted_when_we_hold_the_bytes() {
        let hash = sha256_hex(b"abc");
        let probe = |installed| Probe { os: "Linux".into(), arch: "x86_64".into(), home: String::new(), libc: String::new(), installed, root: "/r".into() };
        assert!(installed_matches(&probe(Some((3, Some(hash.clone())))), 3, &hash));
        assert!(installed_matches(&probe(Some((3, Some(hash.to_ascii_uppercase())))), 3, &hash), "case does not matter");
        assert!(!installed_matches(&probe(Some((3, Some("0".repeat(64))))), 3, &hash));
        assert!(!installed_matches(&probe(Some((4, Some(hash.clone())))), 3, &hash));
        assert!(!installed_matches(&probe(Some((3, None))), 3, &hash), "size alone is not enough when the bytes are here");
        assert!(!installed_matches(&probe(None), 3, &hash));
    }

    #[test]
    fn launcher_hint_is_quoted_for_sh() {
        assert_eq!(
            launcher_path_hint(""),
            "To open folders from a WSL shell with `ferrum .`, add $HOME/.ferrum-server/bin to your PATH, for example: echo 'export PATH=\"$HOME/.ferrum-server/bin:$PATH\"' >> ~/.profile"
        );
        assert_eq!(
            launcher_path_hint("/home/u/.ferrum-server/"),
            "To open folders from a WSL shell with `ferrum .`, add /home/u/.ferrum-server/bin to your PATH, for example: echo 'export PATH=\"/home/u/.ferrum-server/bin:$PATH\"' >> ~/.profile"
        );
        let h = launcher_path_hint("/o'k/$x");
        assert!(h.contains(r#"echo 'export PATH="/o'\''k/\$x/bin:$PATH"' >> ~/.profile"#), "{h}");
    }

    #[cfg(unix)]
    mod launcher {
        use super::super::*;
        use std::path::{Path, PathBuf};

        struct Setup {
            _home: tempfile::TempDir,
            root: PathBuf,
            out: PathBuf,
            work: PathBuf,
        }

        /// Install the launcher into a temp root with a fake `ferrum.exe` that records its
        /// argv (NUL-separated) into `$FAKE_OUT`.
        fn setup() -> Setup {
            let home = tempfile::tempdir().unwrap();
            let base = std::fs::canonicalize(home.path()).unwrap();
            let root = base.join("srv root");
            let exe_dir = base.join("mnt/c/Program Files/Ferrum");
            std::fs::create_dir_all(&exe_dir).unwrap();
            let exe = exe_dir.join("ferrum.exe");
            std::fs::write(&exe, "#!/bin/sh\n[ -z \"${FAKE_SLEEP:-}\" ] || sleep \"$FAKE_SLEEP\"\nprintf '%s\\0' \"$@\" > \"$FAKE_OUT.tmp\"\nmv \"$FAKE_OUT.tmp\" \"$FAKE_OUT\"\n").unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
            let runner = LocalRunner { env: vec![("HOME".into(), base.display().to_string())] };
            let inst = Installer::new(&runner, "Local").with_root(&root.display().to_string());
            let got = inst.install_launcher(&exe.display().to_string()).unwrap();
            assert_eq!(got, format!("{}/bin/ferrum", root.display()));
            let work = base.join("work");
            std::fs::create_dir_all(&work).unwrap();
            Setup { out: base.join("argv"), root, work, _home: home }
        }

        fn run(s: &Setup, distro: Option<&str>, args: &[&str]) -> std::process::Output {
            let mut c = std::process::Command::new(s.root.join("bin/ferrum"));
            c.args(args).current_dir(&s.work).env("FAKE_OUT", &s.out).env_remove("WSL_DISTRO_NAME");
            if let Some(d) = distro {
                c.env("WSL_DISTRO_NAME", d);
            }
            c.output().unwrap()
        }

        fn argv(s: &Setup) -> Vec<String> {
            let raw = std::fs::read(&s.out).unwrap();
            let _ = std::fs::remove_file(&s.out);
            raw.split(|&b| b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8(a.to_vec()).unwrap()).collect()
        }

        fn p(x: &Path) -> String {
            x.display().to_string()
        }

        #[test]
        fn installs_script_and_exe_file() {
            use std::os::unix::fs::PermissionsExt;
            let s = setup();
            let script = s.root.join("bin/ferrum");
            assert_eq!(std::fs::read_to_string(&script).unwrap(), launcher_script());
            assert_eq!(std::fs::metadata(&script).unwrap().permissions().mode() & 0o777, 0o755);
            let exe = std::fs::read_to_string(s.root.join("bin/ferrum-exe")).unwrap();
            assert!(exe.ends_with("mnt/c/Program Files/Ferrum/ferrum.exe\n"), "{exe:?}");
            let names: Vec<_> = std::fs::read_dir(s.root.join("bin")).unwrap().flatten().map(|e| e.file_name()).collect();
            assert_eq!(names.len(), 2, "no temp files left: {names:?}");
            // Values are data, not script text: a relative or multi-line exe path is refused.
            let runner = LocalRunner { env: vec![] };
            let inst = Installer::new(&runner, "Local").with_root(&p(&s.root));
            assert!(inst.install_launcher("relative/ferrum.exe").is_err());
            assert!(inst.install_launcher("/x\n/y").is_err());
            let inst = Installer::new(&runner, "Local").with_root("relative-root");
            assert!(matches!(inst.install_launcher("/mnt/c/ferrum.exe"), Err(InstallError::Failed(_))));
        }

        #[test]
        fn wait_runs_the_exe_with_remote_and_absolute_paths() {
            let s = setup();
            let o = run(&s, Some("Ubuntu"), &["--wait"]);
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            assert_eq!(argv(&s), ["--remote", "wsl+Ubuntu", &p(&s.work)]);
            // Relative paths, `..`, files that do not exist yet, several paths.
            std::fs::create_dir_all(s.work.join("sub/dir")).unwrap();
            let o = run(&s, Some("Ubuntu"), &["-w", "sub/dir/..", "sub/new.txt", "/"]);
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            assert_eq!(argv(&s), ["--remote", "wsl+Ubuntu", &p(&s.work.join("sub")), &p(&s.work.join("sub/new.txt")), "/"]);
            // Hostile names survive intact (`--` ends the options).
            let odd = "a b'c\"$d`e\\f";
            std::fs::create_dir_all(s.work.join(odd)).unwrap();
            let o = run(&s, Some("Ubuntu-24.04"), &["--wait", "--", odd, "-dash"]);
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            assert_eq!(argv(&s), ["--remote", "wsl+Ubuntu-24.04", &p(&s.work.join(odd)), &p(&s.work.join("-dash"))]);
            // A symlinked folder resolves to its target.
            std::os::unix::fs::symlink(s.work.join("sub"), s.work.join("link")).unwrap();
            let o = run(&s, Some("Ubuntu"), &["--wait", "link"]);
            assert!(o.status.success());
            assert_eq!(argv(&s), ["--remote", "wsl+Ubuntu", &p(&s.work.join("sub"))]);
        }

        #[test]
        fn paths_resolve_without_realpath_too() {
            // A PATH with only the tools the fallback uses (no `realpath`).
            let s = setup();
            let tools = s.work.parent().unwrap().join("tools");
            std::fs::create_dir_all(&tools).unwrap();
            for t in ["dirname", "basename", "mv"] {
                let found = ["/usr/bin", "/bin"].iter().map(|d| Path::new(d).join(t)).find(|p| p.exists()).unwrap();
                std::os::unix::fs::symlink(found, tools.join(t)).unwrap();
            }
            let odd = "sp ace'q\"$x";
            std::fs::create_dir_all(s.work.join(odd).join("in")).unwrap();
            std::os::unix::fs::symlink(s.work.join(odd), s.work.join("ln")).unwrap();
            let mut c = std::process::Command::new(s.root.join("bin/ferrum"));
            c.args(["--wait", ".", "ln", "ln/in/new file", odd, "missing/x"])
                .current_dir(&s.work)
                .env("FAKE_OUT", &s.out)
                .env("WSL_DISTRO_NAME", "Ubuntu")
                .env("PATH", &tools);
            let o = c.output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            assert_eq!(
                argv(&s),
                [
                    "--remote",
                    "wsl+Ubuntu",
                    &p(&s.work),
                    &p(&s.work.join(odd)),
                    &p(&s.work.join(odd).join("in/new file")),
                    &p(&s.work.join(odd)),
                    &p(&s.work.join("missing/x")),
                ]
            );
        }

        #[test]
        fn without_wait_it_returns_before_the_app_is_done() {
            let s = setup();
            let t = std::time::Instant::now();
            let mut c = std::process::Command::new(s.root.join("bin/ferrum"));
            c.arg(".").current_dir(&s.work).env("FAKE_OUT", &s.out).env("FAKE_SLEEP", "2").env("WSL_DISTRO_NAME", "Ubuntu");
            let o = c.output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            // `output()` waits for the pipes too: the detached app must not hold them.
            assert!(!s.out.exists(), "returned only after the app finished ({:?})", t.elapsed());
            let t = std::time::Instant::now();
            while !s.out.exists() {
                assert!(t.elapsed() < std::time::Duration::from_secs(60), "the app never ran");
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert_eq!(argv(&s), ["--remote", "wsl+Ubuntu", &p(&s.work)]);
        }

        #[test]
        fn errors_are_explained() {
            let s = setup();
            let o = run(&s, None, &["--wait", "."]);
            assert!(!o.status.success());
            assert!(String::from_utf8_lossy(&o.stderr).contains("ferrum: not running inside WSL"), "{}", String::from_utf8_lossy(&o.stderr));
            let o = run(&s, Some("Ubuntu"), &["--bogus"]);
            assert_eq!(o.status.code(), Some(2));
            let o = run(&s, Some("Ubuntu"), &["--help"]);
            assert!(o.status.success() && String::from_utf8_lossy(&o.stdout).contains("usage: ferrum"));
            // The recorded exe is gone (Ferrum moved / uninstalled).
            let exe = std::fs::read_to_string(s.root.join("bin/ferrum-exe")).unwrap();
            std::fs::remove_file(exe.trim_end()).unwrap();
            let o = run(&s, Some("Ubuntu"), &["--wait"]);
            assert!(!o.status.success());
            assert!(String::from_utf8_lossy(&o.stderr).contains("Ferrum was not found at"), "{}", String::from_utf8_lossy(&o.stderr));
            // The data file is missing.
            std::fs::remove_file(s.root.join("bin/ferrum-exe")).unwrap();
            let o = run(&s, Some("Ubuntu"), &["--wait"]);
            assert!(!o.status.success());
            assert!(String::from_utf8_lossy(&o.stderr).contains("ferrum-exe is missing"), "{}", String::from_utf8_lossy(&o.stderr));
            assert!(!s.out.exists());
        }

        #[test]
        fn server_cleanup_keeps_the_launcher() {
            let s = setup();
            let runner = LocalRunner { env: vec![("HOME".into(), p(s.root.parent().unwrap()))] };
            let inst = Installer::new(&runner, "Local").with_root(&p(&s.root));
            // A `bin/ferrum-server` would make `bin` look like a version dir: still kept.
            std::fs::write(s.root.join("bin/ferrum-server"), "not a server").unwrap();
            let a = inst.ensure("0.1.0", b"fake server one").unwrap();
            let b = inst.ensure("0.1.1", b"fake server two").unwrap();
            assert!(!Path::new(&a).exists(), "old version removed");
            assert!(Path::new(&b).exists());
            assert!(s.root.join("bin/ferrum").exists() && s.root.join("bin/ferrum-exe").exists(), "launcher kept");
            let o = run(&s, Some("Ubuntu"), &["--wait"]);
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        }
    }
}

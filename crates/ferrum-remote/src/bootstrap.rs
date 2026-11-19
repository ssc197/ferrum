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

fn run_with_timeout(mut cmd: Command, stdin: Option<&[u8]>, timeout: Duration) -> std::io::Result<Output> {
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

const PROBE_SCRIPT: &str = r#"set -u
root="${1:-}"; build="$2"
[ -n "$root" ] || root="$HOME/.ferrum-server"
printf 'root=%s\n' "$root"
printf 'arch=%s\n' "$(uname -m)"
printf 'home=%s\n' "$HOME"
if ls /lib/ld-musl-* >/dev/null 2>&1; then printf 'libc=musl\n'; else printf 'libc=glibc\n'; fi
f="$root/$build/ferrum-server"
if [ -f "$f" ] && [ -x "$f" ]; then
  printf 'installed=1\n'
  printf 'size=%s\n' "$(wc -c < "$f" | tr -d ' ')"
  if command -v sha256sum >/dev/null 2>&1; then printf 'sha256=%s\n' "$(sha256sum "$f" | cut -d' ' -f1)"; fi
else
  printf 'installed=0\n'
fi
"#;

const INSTALL_SCRIPT: &str = r#"set -eu
root="${1:-}"; build="$2"; size="$3"; hash="$4"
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
if command -v sha256sum >/dev/null 2>&1; then
  h=$(sha256sum "$t" | cut -d' ' -f1)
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
  case "$b" in *[!A-Za-z0-9._-]*) continue;; esac
  [ -f "$v/ferrum-server" ] || continue
  rm -rf "$v"
done
echo "installed=$d/ferrum-server"
"#;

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
            arch: kv(&out, "arch").unwrap_or_default(),
            home: kv(&out, "home").unwrap_or_default(),
            libc: kv(&out, "libc").unwrap_or_default(),
            installed,
            root: kv(&out, "root").unwrap_or_default(),
        })
    }

    /// Make sure `bin` is installed; returns the absolute Linux path of the server binary.
    pub fn ensure(&self, version: &str, bin: &[u8]) -> Result<String, InstallError> {
        let build = build_id(version, bin);
        let hash = sha256_hex(bin);
        let p = self.probe(&build)?;
        if let Some((barch, dynamic)) = elf_info(bin) {
            if barch != p.arch {
                return Err(InstallError::WrongArch { binary: barch.into(), distro: p.arch });
            }
            if dynamic && p.libc == "musl" {
                return Err(InstallError::NeedsGlibc);
            }
        }
        let path = format!("{}/{build}/ferrum-server", p.root.trim_end_matches('/'));
        if let Some((size, sum)) = &p.installed
            && *size == bin.len() as u64
            && sum.as_deref().is_none_or(|s| s == hash)
        {
            return Ok(path);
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
            Some(p) => Ok(p),
            None => Err(InstallError::Failed(format!("install script said: {out}"))),
        }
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
}

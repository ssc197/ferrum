//! The Linux `ferrum-server` binary the Windows build installs into a distribution.
//!
//! Sources, first match wins:
//! 1. `FERRUM_SERVER_BIN` — a path to a server binary (development builds: point it at
//!    `target/x86_64-unknown-linux-musl/release-server/ferrum-server` built by
//!    `scripts/build-server.sh`, copied to the Windows side or reached through
//!    `\\wsl.localhost\...`).
//! 2. `ferrum-server` next to the executable (a packaging that ships it beside the exe).
//! 3. The binary embedded at build time (cargo feature `embed-server`; `build.rs` takes it
//!    from `FERRUM_EMBED_SERVER` or the default musl build path).
//!
//! The installer keys the install directory by the binary's hash, so whichever source is
//! used, the distro runs exactly that binary.

use std::borrow::Cow;
use std::path::PathBuf;

include!(concat!(env!("OUT_DIR"), "/server_embed.rs"));

/// The server bytes to install (read on the bootstrap thread, never on the UI thread).
pub fn server_binary() -> Result<Cow<'static, [u8]>, String> {
    if let Some(p) = std::env::var_os("FERRUM_SERVER_BIN").filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        return std::fs::read(&p).map(Cow::Owned).map_err(|e| format!("cannot read the server binary {} (FERRUM_SERVER_BIN): {e}", p.display()));
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_path_buf())) {
        let p = dir.join("ferrum-server");
        if p.is_file() {
            return std::fs::read(&p).map(Cow::Owned).map_err(|e| format!("cannot read {}: {e}", p.display()));
        }
    }
    match EMBEDDED_SERVER {
        Some(b) if !b.is_empty() => Ok(Cow::Borrowed(b)),
        _ => Err("this build does not contain the Linux server (build with --features embed-server, or set FERRUM_SERVER_BIN)".into()),
    }
}

/// The server for a remote host whose `uname -m` is `arch`: x86_64 is [`server_binary`];
/// aarch64 is `FERRUM_SERVER_BIN_AARCH64`, else `ferrum-server-aarch64` next to the
/// executable (built by `scripts/build-server.sh --target aarch64-unknown-linux-musl`);
/// anything else (or a missing aarch64 build) is "not supported yet". The binary's ELF
/// architecture must match.
pub fn server_binary_for(arch: &str) -> Result<Cow<'static, [u8]>, String> {
    let unsupported = || format!("this server's architecture is not supported yet: {arch}");
    let (want, bin) = match arch {
        "x86_64" | "amd64" => ("x86_64", server_binary()?),
        "aarch64" | "arm64" => {
            let p = std::env::var_os("FERRUM_SERVER_BIN_AARCH64")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .or_else(|| std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("ferrum-server-aarch64"))).filter(|p| p.is_file()))
                .ok_or_else(unsupported)?;
            ("aarch64", std::fs::read(&p).map(Cow::Owned).map_err(|e| format!("cannot read {}: {e}", p.display()))?)
        }
        _ => return Err(unsupported()),
    };
    match ferrum_remote::bootstrap::elf_info(&bin) {
        Some((a, _)) if a != want => Err(unsupported()),
        _ => Ok(bin),
    }
}

/// Whether this build carries the server itself.
pub fn embedded() -> bool {
    EMBEDDED_SERVER.is_some_and(|b| !b.is_empty())
}

/// Scripted tests (`--remote test+direct`): the server binary started as a child process.
/// `FERRUM_TEST_SERVER`, else `ferrum-server` next to this executable (cargo puts both in
/// `target/<profile>/`).
pub fn test_server_path() -> PathBuf {
    if let Some(p) = std::env::var_os("FERRUM_TEST_SERVER").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    // Integration tests run from target/<profile>/deps.
    for d in [dir.clone(), dir.parent().map(|p| p.to_path_buf()).unwrap_or_default()] {
        let p = d.join("ferrum-server");
        if p.is_file() {
            return p;
        }
    }
    dir.join("ferrum-server")
}

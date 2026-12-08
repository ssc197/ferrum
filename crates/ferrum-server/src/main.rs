//! `ferrum-server`: the headless half of Ferrum's remote development (WSL first).
//!
//! Started by the Windows client as `wsl.exe -d <distro> --cd ~ -e <path>/ferrum-server
//! --stdio`; speaks `ferrum-remote-proto` on stdin / stdout, logs to stderr. It hosts the
//! workspace services (file tree, watcher, finder, search, replace, git, settings), the
//! language servers and the terminals, and owns nothing that outlives it: when stdin
//! closes it stops every service, kills every process it started (it is a child
//! subreaper, so grandchildren come back to it) and removes its temp dirs.
//!
//! Other flags: `--version` (prints `ferrum-server <version> <build id>`), `--build-id`.

// The server is a Linux program; on other targets it only builds (so `cargo check
// --workspace` works on the Windows client machine) and refuses to run.
#[cfg(unix)]
mod agent;
#[cfg(unix)]
mod conv;
#[cfg(unix)]
mod env;
#[cfg(unix)]
mod fs;
#[cfg(unix)]
mod host;
#[cfg(unix)]
mod loginenv;
#[cfg(unix)]
mod lsp;
#[cfg(unix)]
mod relay;
#[cfg(unix)]
mod services;
#[cfg(unix)]
mod switches;
#[cfg(unix)]
mod term;
#[cfg(unix)]
mod tree;

use std::io::Write;

/// Changes whenever the binary changes: the crate version plus a hash of the executable's
/// own build (set by the bootstrap from the file it installs, see `ferrum-remote`); a
/// development build uses the version and the compile-time `FERRUM_BUILD_ID` if given.
pub fn build_id() -> String {
    option_env!("FERRUM_BUILD_ID").map(str::to_string).unwrap_or_else(|| format!("dev-{}", env!("CARGO_PKG_VERSION")))
}

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

struct StderrLog {
    level: log::LevelFilter,
}

impl log::Log for StderrLog {
    /// The app's rule (`ferrum_platform::logfilter`): only Ferrum's own targets follow
    /// FERRUM_SERVER_LOG; every other library stays at Warn (one could log the bytes it relays).
    fn enabled(&self, m: &log::Metadata) -> bool {
        ferrum_platform::logfilter::allowed(m.target(), m.level(), self.level)
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            let _ = writeln!(std::io::stderr(), "ferrum-server [{}] {}: {}", r.level(), r.target(), r.args());
        }
    }
    fn flush(&self) {}
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--version") => {
            println!("ferrum-server {VERSION} {}", build_id());
            return;
        }
        Some("--build-id") => {
            println!("{}", build_id());
            return;
        }
        // Internal: run by the user's login shell to report its environment (see
        // `env::capture_login_env`).
        #[cfg(unix)]
        Some("--printenv") => {
            loginenv::print_env();
            return;
        }
        // Internal: the agent reaper (`ferrum_agent::transport::reaper_main`): this binary
        // as the parent of one agent process tree (see `agent.rs`).
        #[cfg(unix)]
        Some(ferrum_agent::transport::REAPER_ARG) => {
            let rest: Vec<std::ffi::OsString> = std::env::args_os().skip(2).collect();
            ferrum_agent::transport::reaper_main(&rest);
        }
        Some("--stdio") => {
            // No spelling of the Vault address (ASCII case ignored) is inherited by anything
            // this server starts: terminals, language servers, probes, agents.
            // An agent gets one only from its spawn request,
            // for this server's own relay port. Before the logger and before any thread.
            let names: Vec<std::ffi::OsString> = std::env::vars_os().map(|(k, _)| k).filter(|k| ferrum_agent::launchguard::is_vault_url_var(k)).collect();
            for k in names {
                // SAFETY: single-threaded here: nothing else reads or writes the environment.
                unsafe { std::env::remove_var(k) };
            }
        }
        _ => {
            eprintln!("usage: ferrum-server --stdio | --version | --build-id");
            std::process::exit(2);
        }
    }
    let level = match std::env::var("FERRUM_SERVER_LOG").as_deref() {
        Ok("trace") => log::LevelFilter::Trace,
        Ok("debug") => log::LevelFilter::Debug,
        Ok("info") => log::LevelFilter::Info,
        Ok("error") => log::LevelFilter::Error,
        _ => log::LevelFilter::Warn,
    };
    let logger: &'static StderrLog = Box::leak(Box::new(StderrLog { level }));
    let _ = log::set_logger(logger);
    log::set_max_level(level);
    #[cfg(unix)]
    std::process::exit(host::run());
    #[cfg(not(unix))]
    {
        eprintln!("ferrum-server runs inside Linux (a WSL distro)");
        std::process::exit(2);
    }
}

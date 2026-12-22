//! Which log records a Ferrum logger writes (a key must never reach
//! the trace log). Fail closed by allowlist: only Ferrum's own targets follow the chosen level;
//! every other target (a third-party library: the HTTP client and its protocol crate, which log
//! the bytes they send at TRACE, the TLS library, the GPU stack, anything added later) is capped
//! at Warn whatever the level says. Every logger of the workspace's programs uses [`allowed`]:
//! the app's (`ferrum::applog`) and the remote server's. Of the test recorders only
//! ferrum-vault's `protection_service` uses it (to prove what the app would log); the others
//! record every target at every level, which is stricter.

/// The workspace's crates (`crates/*`, `-` as `_`) after `ferrum_`, besides `ferrum` itself.
/// Kept without the prefix: `ferrum-server` must not hold the name of the vault crate
/// (`vault_relay::the_server_does_not_link_the_vault` reads its binary for it).
pub const OWN_CRATES: &[&str] = &[
    "agent",
    "collab",
    "components",
    "gfx",
    "grammar_pack",
    "lsp",
    "platform",
    "remote",
    "remote_proto",
    "server",
    "syntax",
    "term",
    "text",
    "unpack",
    "vault",
    "workspace",
];

/// The explicit targets Ferrum's own code logs under (`lsp`: the language servers' trace output).
pub const OWN_EXPLICIT: &[&str] = &["ferrum", "lsp"];

/// A target of Ferrum's own code: a workspace crate (or a module under one), or one of
/// [`OWN_EXPLICIT`].
pub fn own_target(target: &str) -> bool {
    let first = target.split("::").next().unwrap_or(target);
    OWN_EXPLICIT.contains(&first) || first.strip_prefix("ferrum_").is_some_and(|c| OWN_CRATES.contains(&c))
}

/// Whether a record of `target` at `level` is written when the chosen level is `max`.
pub fn allowed(target: &str, level: log::Level, max: log::LevelFilter) -> bool {
    let cap = if own_target(target) { max } else { max.min(log::LevelFilter::Warn) };
    level <= cap
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_own_targets_go_below_warn() {
        use log::{Level, LevelFilter};
        assert!(allowed("ferrum_vault::service", Level::Trace, LevelFilter::Trace));
        assert!(!allowed("ferrum_vault::service", Level::Debug, LevelFilter::Info));
        assert!(allowed("ferrum", Level::Trace, LevelFilter::Trace) && allowed("lsp", Level::Debug, LevelFilter::Debug));
        assert!(!allowed("ferrum_", Level::Info, LevelFilter::Trace) && !allowed("lspx", Level::Info, LevelFilter::Trace));
        for t in ["ureq_proto::util", "ureq", "rustls", "wgpu_core", "ferrumite", "ferrum_vaultx", "anything"] {
            assert!(!allowed(t, Level::Info, LevelFilter::Trace), "{t}");
            assert!(allowed(t, Level::Warn, LevelFilter::Trace), "{t}");
            assert!(!allowed(t, Level::Warn, LevelFilter::Error), "{t}: never above the chosen level");
        }
    }

    /// Every workspace crate is listed: a new crate fails here until it is added (its logs would
    /// otherwise be capped at Warn, which fails closed but hides them).
    #[test]
    fn every_workspace_crate_is_an_own_target() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("crates/");
        let mut n = 0;
        for e in std::fs::read_dir(crates).unwrap() {
            let p = e.unwrap().path();
            if p.join("Cargo.toml").is_file() {
                let name = p.file_name().unwrap().to_string_lossy().replace('-', "_");
                assert!(name == "ferrum" || name.strip_prefix("ferrum_").is_some_and(|c| OWN_CRATES.contains(&c)), "{name} is not in OWN_CRATES");
                assert!(own_target(&name) && own_target(&format!("{name}::a::b")), "{name}");
                n += 1;
            }
        }
        assert!(n >= 16, "{n} crates found");
    }
}

//! The server's test switches: read from the server's own
//! environment, compiled into debug builds only (the tests run debug builds). A release server
//! has none of them: not the names, not the reads. Each could only take something away (the
//! relay refuses a caller or cannot listen, the server reports fewer capabilities or another
//! architecture, a test service panics), never give a caller anything.

/// `FERRUM_SERVER_WITHOUT_CAPS` (comma separated): answer like an older build that lacks
/// capability `cap`.
#[cfg(debug_assertions)]
pub fn without_cap(cap: &str) -> bool {
    std::env::var("FERRUM_SERVER_WITHOUT_CAPS").is_ok_and(|w| w.split(',').any(|c| c == cap))
}

#[cfg(not(debug_assertions))]
pub fn without_cap(_cap: &str) -> bool {
    false
}

/// `FERRUM_SERVER_TEST_ARCH`: the architecture the server says its host has (the handshake and
/// the platform of the language servers it stores), so a test can stand for a host of another
/// architecture, or of one no language server is built for.
#[cfg(debug_assertions)]
pub fn arch() -> String {
    std::env::var("FERRUM_SERVER_TEST_ARCH").unwrap_or_else(|_| std::env::consts::ARCH.to_string())
}

#[cfg(not(debug_assertions))]
pub fn arch() -> String {
    std::env::consts::ARCH.to_string()
}

/// `FERRUM_SERVER_TEST_HOOKS`: the test hooks below may act (a finder query that panics, the
/// relay's caller taken as another user or unknown).
#[cfg(debug_assertions)]
pub fn hooks() -> bool {
    std::env::var_os("FERRUM_SERVER_TEST_HOOKS").is_some()
}

#[cfg(not(debug_assertions))]
pub fn hooks() -> bool {
    false
}

/// `FERRUM_SERVER_TEST_RELAY_OWNER` (with [`hooks`]): `other` or `unknown`, the user the relay
/// takes every caller for.
#[cfg(debug_assertions)]
pub fn relay_owner() -> Option<String> {
    if !hooks() {
        return None;
    }
    std::env::var("FERRUM_SERVER_TEST_RELAY_OWNER").ok()
}

#[cfg(not(debug_assertions))]
pub fn relay_owner() -> Option<String> {
    None
}

/// `FERRUM_SERVER_TEST_RELAY_FAILS`: a relay that cannot listen.
#[cfg(debug_assertions)]
pub fn relay_fails() -> bool {
    std::env::var_os("FERRUM_SERVER_TEST_RELAY_FAILS").is_some()
}

#[cfg(not(debug_assertions))]
pub fn relay_fails() -> bool {
    false
}

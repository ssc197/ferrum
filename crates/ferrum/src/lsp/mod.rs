//! Language intelligence over LSP: document sync, diagnostics + Problems panel,
//! completion with snippets, hover, signature help, navigation (definition, references,
//! symbols, back/forward history), rename, formatting and code actions.
//!
//! Everything runs on the UI thread on top of the non-blocking `ferrum-lsp` client:
//! requests return ids, responses arrive as events drained in [`wake`]. State lives in
//! one `Rc<RefCell<LspState>>` ([`Lsp`]) shared by the editor extension, overlays,
//! the Problems panel and the commands.
//!
//! Workbench hooks (one line each in shared code): [`install`], [`settings_changed`],
//! [`after_event`], [`mouse_event`], [`nav::before_jump`], [`format_on_save`] (the save
//! pipeline's `will_save` hook), [`stop_all`] (workspace trust revoked), [`shutdown`],
//! [`dump_state`]. Document sync is a bus subscriber ([`sync::LspSync`]).
//!
//! Trust: a document gets a server only when `trust::decide` trusts BOTH its own location
//! and the server root (`root_for`); others are listed in `LspState::restricted` (status
//! hint + `workbench.trust.trustFileFolder`). The server table / `workspace/configuration`
//! come from the trust-aware settings. Every spawn goes through [`check_command`] (absolute
//! program, no relative PATH entry, not inside an untrusted folder). Servers stop on a
//! folder switch and when trust is revoked ([`stop_all`]).
//! Every server-computed edit carries the buffer version it was computed against and is
//! dropped (or answered `applied: false`) when the document moved on.

pub mod backend;
pub mod commands;
pub mod completion;
pub mod config;
pub mod diagnostics;
pub mod edits;
pub mod folding;
pub mod gopls;
pub mod hover;
pub mod limits;
pub mod markdown;
pub mod md_targets;
pub mod links;
pub mod nav;
pub mod problems;
pub mod signature;
pub mod snippet;
pub mod state;
pub mod supervision;
pub mod symbols;
mod status;
mod sync;

#[allow(unused_imports)]
use ferrum_lsp::Requests as _;
use crate::docs::DocId;
use crate::notify::Level;
use crate::workbench::Workbench;
use ferrum_gfx::{Cx, Event};
use ferrum_lsp::lsp_types::{MessageType, Uri};
use backend::{ManagerEvent, Mgr, ServerKey};
use crate::host::HostPath;
use ferrum_lsp::uri::{normalize_uri_str, path_to_uri};
use ferrum_lsp::{LspEvent, LspManager, ManagerOptions, ProgressUpdate};
use serde_json::{Value, json};
use state::{LspState, Pending, Progress, SrvState, SrvStatus, TrackedDoc};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Handle stored in the workbench (`wb.lsp`).
#[derive(Clone)]
pub struct Lsp(pub Rc<RefCell<LspState>>);

impl Default for Lsp {
    fn default() -> Self {
        Lsp(Rc::new(RefCell::new(LspState::default())))
    }
}

pub(crate) fn rc(wb: &Workbench) -> Rc<RefCell<LspState>> {
    wb.lsp.0.clone()
}

/// Register the extension, the Problems panel, commands and start the manager.
pub fn install(wb: &mut Workbench) {
    let rc = rc(wb);
    {
        let mut s = rc.borrow_mut();
        if s.installed {
            return;
        }
        s.installed = true;
        if wb.commands.test_mode && std::env::var_os("FERRUM_LSP_SIM_CLOCK").is_some() {
            SIM_CLOCK.get_or_init(ferrum_lsp::supervisor::ManualClock::new);
        }
        s.enabled = config::enabled(&wb.settings) && wb.features.on(crate::features::Feature::LanguageServers);
        s.settings_json = config::configuration_for(wb);
        log_workspace_keys(&mut s, None);
        let tables = config::server_tables(wb);
        s.manager = new_manager(wb, &tables, &s.settings_json);
        s.limits = Some(compute_limits(wb, &tables));
        s.colors = diagnostics::Colors::from_theme(&wb.theme);
        // One watcher for the whole app: the LSP only adds directories to the workbench's.
        s.fs_watcher = wb.watcher.as_ref().map(ferrum_workspace::Watcher::scoped);
        // (Installed live, with documents already open: they are looked at on the next wake.)
        s.reconcile_needed = true;
    }
    wb.add_extension(Box::new(sync::LspExtension { lsp: rc.clone() }));
    wb.subscribe(Rc::new(sync::LspSync { lsp: rc.clone() }));
    wb.register_panel_view(Box::new(problems::ProblemsView::new(rc.clone())));
    commands::register(wb);
}

/// Scripted tests only (`FERRUM_LSP_SIM_CLOCK=1`): the supervisors' clock moves only when the
/// script step `advance-lsp-clock <secs>` says so, so hours of idle time cost
/// microseconds (the same seam the `ferrum-lsp` tests use).
pub(crate) static SIM_CLOCK: std::sync::OnceLock<std::sync::Arc<ferrum_lsp::supervisor::ManualClock>> = std::sync::OnceLock::new();

/// The manager for the window's host: a local `LspManager` whose every spawn goes through
/// [`check_command`], or — in a remote window — the server-side manager of the connected
/// host (`None` while it is not connected). Configs, settings, limits and trust go to it.
fn new_manager(wb: &Workbench, tables: &config::ServerTables, settings: &config::ConfigTable) -> Option<Mgr> {
    // Language servers switched off: no manager on any path (install, stop_all, settings_changed),
    // so nothing can be spawned and no hosted manager is opened on a remote server.
    if crate::features::refused(wb, crate::features::Feature::LanguageServers, "new_manager") {
        return None;
    }
    if wb.host.is_remote() {
        let conn = wb.host.conn()?;
        let mut m = Mgr::remote(ferrum_remote::RemoteLsp::new(conn, wb.waker.clone()), wb.host.generation());
        // What the host may start from its store of language servers: the files of this
        // build's component list for the host's platform (none for a host that keeps none).
        if let Some(r) = m.remote_mut() {
            r.lsp.set_host_files(crate::components::language_servers::host_files(wb));
        }
        send_remote_trust(wb, &mut m);
        m.set_configs_scoped(tables.base.clone(), tables.scoped.clone());
        m.set_settings_scoped(settings.base.clone(), settings.scoped.clone());
        apply_limits(&mut m, &compute_limits(wb, tables));
        return Some(m);
    }
    Some(Mgr::Local(new_local_manager(wb, tables, settings)))
}

/// Trust decisions for the server-side spawn check of a remote manager: the open remote
/// folder when (and only when) it is trusted. The server refuses to start a language server
/// for any root not under one of these (in addition to this side's rule).
fn send_remote_trust(wb: &Workbench, m: &mut Mgr) {
    let trusted: Vec<ferrum_remote::RemotePath> =
        wb.workspace.as_ref().and_then(|w| w.root.as_remote().cloned()).filter(|_| wb.is_trusted()).into_iter().collect();
    if let Some(r) = m.remote_mut() {
        let want = (trusted, Vec::new());
        if r.trust_sent.as_ref() != Some(&want) {
            r.lsp.set_trust(&want.0, &want.1);
            r.trust_sent = Some(want);
        }
    }
}

fn new_local_manager(wb: &Workbench, tables: &config::ServerTables, settings: &config::ConfigTable) -> LspManager {
    let opts = ManagerOptions { shutdown_timeout: Duration::from_millis(1500), ..Default::default() };
    let mut m = match SIM_CLOCK.get() {
        Some(clock) => LspManager::with_clock(
            tables.base.clone(),
            wb.waker.clone(),
            opts,
            clock.clone(),
            ferrum_lsp::supervisor::SamplerConfig::default(),
        ),
        None => LspManager::with_options(tables.base.clone(), wb.waker.clone(), opts),
    };
    m.set_configs_scoped(tables.base.clone(), tables.scoped.iter().filter_map(|(p, c)| Some((p.as_local()?.to_path_buf(), c.clone()))).collect());
    m.set_settings_scoped(settings.base.clone(), settings.scoped.iter().filter_map(|(p, c)| Some((p.as_local()?.to_path_buf(), c.clone()))).collect());
    m.set_command_check(std::sync::Arc::new(check_command));
    let l = compute_limits(wb, tables);
    m.set_default_limits(l.default);
    for (lang, v) in &l.per_language {
        m.set_limits(lang, Some(*v));
    }
    m
}

/// The limits the settings ask for, mapped to the primary language id of the server each
/// language belongs to (the manager keys its overrides that way).
fn compute_limits(wb: &Workbench, tables: &config::ServerTables) -> limits::LimitSet {
    let mut set = limits::compute(&wb.settings, ferrum_lsp::ResourceLimits::default());
    let primary = |lang: &str| -> String {
        tables
            .base
            .iter()
            .chain(tables.scoped.iter().flat_map(|(_, c)| c.iter()))
            .find(|c| c.language_ids.iter().any(|l| l == lang))
            .and_then(|c| c.language_ids.first().cloned())
            .unwrap_or_else(|| lang.to_string())
    };
    set.per_language = set.per_language.into_iter().map(|(l, v)| (primary(&l), v)).collect();
    // Scripted tests only: `FERRUM_LSP_HARD_CONFIRM=<samples>,<ms>` shortens the "N samples
    // spanning >= 10 s above the hard limit" rule so a kill test does not wait 10 s per kill.
    if wb.commands.test_mode
        && let Some((n, ms)) = std::env::var("FERRUM_LSP_HARD_CONFIRM").ok().and_then(|v| {
            let (a, b) = v.split_once(',')?;
            Some((a.trim().parse::<u32>().ok()?, b.trim().parse::<u64>().ok()?))
        })
    {
        let d = std::time::Duration::from_millis(ms);
        set.default = set.default.with_hard_confirmation(n, d);
        for v in set.per_language.values_mut() {
            *v = v.with_hard_confirmation(n, d);
        }
    }
    set
}

fn apply_limits(m: &mut Mgr, set: &limits::LimitSet) {
    m.set_default_limits(set.default);
    for (lang, l) in &set.per_language {
        m.set_limits(lang, Some(*l));
    }
}

/// The program check run right before every server spawn (first start and restarts):
/// resolve the command to an absolute path ([`ferrum_lsp::resolve_program`]: no relative
/// path, no relative `PATH` entry; a server that is not found there may be the one installed
/// as a component) and refuse a program that lives in a folder the trust
/// decision does not trust while being inside the server root, or in a folder recorded
/// untrusted.
pub fn check_command(cfg: &ferrum_lsp::ServerConfig, root: &Path) -> Result<PathBuf, ferrum_lsp::ProgramError> {
    use ferrum_lsp::ProgramError::Refused;
    if let Some(bad) = crate::trust::untrusted_inside(root) {
        return Err(Refused(format!("the server root {} contains the untrusted folder {}", root.display(), bad.display())));
    }
    let path_env = cfg.env.get("PATH").map(std::ffi::OsString::from).or_else(|| std::env::var_os("PATH"));
    let program = match ferrum_lsp::resolve_program(&cfg.command, path_env.as_deref(), root) {
        // What the user set and what `PATH` holds come first. Only a program that is not found,
        // asked for by the bare name of a server Ferrum can install, is taken from the installed
        // components (size and SHA-256 checked), and only for a root whose code may run: a folder
        // that is not trusted gets no server this way. The checks below apply to it as well.
        // A language with several default servers: one of the later ones on `PATH` is the
        // user's own and comes before an installed copy of this one (the manager asks for it next).
        Err(ferrum_lsp::ProgramError::NotFound(why)) => {
            let other_on_path = cfg.alternatives.iter().any(|(command, _)| ferrum_lsp::resolve_program(command, path_env.as_deref(), root).is_ok());
            let installed = if !other_on_path && crate::trust::code_allowed(root) { crate::components::language_servers::program(&cfg.command) } else { None };
            // gopls is built by the user's Go into Go's own directory, which is often not on
            // `PATH`: the user's program all the same.
            let in_go = (cfg.command == gopls::COMMAND).then(|| ferrum_lsp::gotool::find(gopls::COMMAND, &|name| cfg.env.get(name).map(std::ffi::OsString::from))).flatten();
            in_go.or(installed).ok_or(ferrum_lsp::ProgramError::NotFound(why))?
        }
        found => found?,
    };
    // `paths`: Windows compares case-insensitively and without the `\\?\` prefix that
    // `canonicalize` adds there (junctions / symlinks / 8.3 names resolved).
    use ferrum_platform::paths;
    let real = paths::canonicalize(&program).map_err(|e| Refused(format!("{}: {e}", program.display())))?;
    let root_real = paths::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    for p in [program.as_path(), real.as_path()] {
        let dir = p.parent().unwrap_or(p);
        let decision = crate::trust::decide(dir);
        if decision == crate::trust::Decision::Untrusted {
            return Err(Refused(format!("`{}` lies in a folder that is not trusted", p.display())));
        }
        if (paths::starts_with(dir, &root_real) || paths::starts_with(dir, root)) && decision != crate::trust::Decision::Trusted {
            return Err(Refused(format!("`{}` lies inside the untrusted folder {}", p.display(), root.display())));
        }
    }
    // Spawn the resolved path itself (not the canonical one: rustup-style proxies dispatch
    // on the name they are started as).
    Ok(program)
}

/// Settings were (re)loaded: refresh the server table and `workspace/configuration`.
pub fn settings_changed(wb: &mut Workbench) {
    let rc = rc(wb);
    let mut s = rc.borrow_mut();
    if !s.installed {
        return;
    }
    let enabled = config::enabled(&wb.settings) && wb.features.on(crate::features::Feature::LanguageServers);
    let tables = config::server_tables(wb);
    let settings = config::configuration_for(wb);
    s.colors = diagnostics::Colors::from_theme(&wb.theme);
    if enabled != s.enabled {
        s.enabled = enabled;
        let settings_json = s.settings_json.clone();
        if !enabled {
            // Dropping the manager stops every server on detached threads.
            s.manager = new_manager(wb, &tables, &settings_json);
            s.docs.clear();
            s.servers.clear();
            s.files.clear();
            s.problems_version += 1;
        } else if s.manager.is_none() {
            // Switched on again (Language servers was off: there was no manager).
            s.manager = new_manager(wb, &tables, &settings);
        }
        s.reconcile_needed = true;
    }
    let settings_differ = settings != s.settings_json;
    if let Some(m) = s.manager.as_mut() {
        m.set_configs_scoped(tables.base.clone(), tables.scoped.clone());
        if settings_differ {
            m.set_settings_scoped(settings.base.clone(), settings.scoped.clone());
        }
    }
    let new_limits = compute_limits(wb, &tables);
    if s.limits.as_ref() != Some(&new_limits) {
        let old = s.limits.take();
        if let Some(m) = s.manager.as_mut() {
            if let Some(old) = &old {
                for lang in old.per_language.keys().filter(|l| !new_limits.per_language.contains_key(*l)) {
                    m.set_limits(lang, None);
                }
            }
            apply_limits(m, &new_limits);
        }
        // A warning badge belongs to the limits it was raised under.
        for e in s.servers.values_mut() {
            e.warned = None;
        }
        s.limits = Some(new_limits);
    }
    let old = std::mem::replace(&mut s.settings_json, settings);
    if settings_differ {
        log_workspace_keys(&mut s, Some(&old));
    }
    s.skipped.clear();
    s.restricted.clear();
    s.restricted_inside.clear();
    s.reconcile_needed = true;
}

/// Log (once per change) which workspace-layer keys language servers are answered, and
/// which of them name absolute paths outside the folder (README: residual risk).
fn log_workspace_keys(s: &mut LspState, old: Option<&config::ConfigTable>) {
    let t = &s.settings_json;
    if t.workspace_keys.is_empty() || old.is_some_and(|o| o.workspace_keys == t.workspace_keys && o.outside_paths == t.outside_paths) {
        return;
    }
    let line = format!(
        "workspace settings sent to language servers: {}{}",
        t.workspace_keys.join(", "),
        if t.outside_paths.is_empty() {
            String::new()
        } else {
            format!(" — pointing outside the folder: {}", t.outside_paths.join(", "))
        }
    );
    log::info!("{line}");
    s.log_line(line);
}

/// A trust decision changed: when trust was `revoked` every server stops; otherwise the
/// documents skipped for trust are reconsidered by the next reconcile.
pub fn trust_changed(wb: &mut Workbench, revoked: bool) {
    if revoked {
        stop_all(wb, "trust revoked");
        return;
    }
    let rc = rc(wb);
    let mut s = rc.borrow_mut();
    s.skipped.clear();
    s.restricted.clear();
    s.restricted_inside.clear();
    s.reconcile_needed = true;
}

/// Stop every server now (non-blocking: they shut down on detached threads) and forget
/// the documents they had open. Used when workspace trust is revoked and on every folder
/// switch; the next reconcile starts what the new state allows.
pub fn stop_all(wb: &mut Workbench, why: &str) {
    let rc = rc(wb);
    let mut s = rc.borrow_mut();
    if !s.installed {
        return;
    }
    let had = !s.servers.is_empty();
    let tables = config::server_tables(wb);
    let settings_json = s.settings_json.clone();
    if let Some(m) = s.manager.as_mut().filter(|m| m.is_remote()) {
        // The server stops its language servers (the old channel closes with the manager).
        m.shutdown_blocking(Duration::ZERO);
    }
    s.manager = new_manager(wb, &tables, &settings_json);
    s.docs.clear();
    s.servers.clear();
    s.skipped.clear();
    s.restricted.clear();
    s.restricted_inside.clear();
    s.files.clear();
    s.problems_version += 1;
    s.pending.clear();
    // Pending format-on-save waits stay: their deadline resumes the saves (unformatted).
    s.edit_jobs.clear();
    s.completion = None;
    s.signature = None;
    s.hover = None;
    s.rename = None;
    s.reconcile_needed = true;
    if had {
        s.log_line(format!("{why}: language servers stopped"));
    }
}

/// The window left its remote host. The manager made for that host's connection goes with it:
/// the next host's first connection has the same generation number as the old host's first, so
/// the number alone would take the old manager (whose connection is closed) for the new one's
/// and no server would ever start there.
pub fn host_left(wb: &Workbench) {
    let rc = rc(wb);
    let mut s = rc.borrow_mut();
    if s.manager.as_ref().is_some_and(Mgr::is_remote) {
        s.manager = None;
    }
}

/// Hand the manager to the caller (application exit shuts it down concurrently with the
/// shells, see `Workbench::shutdown_services`).
pub fn take_manager(wb: &Workbench) -> Option<Mgr> {
    rc(wb).borrow_mut().manager.take()
}

/// The mouse reached the language-server status item (its tooltip opens): refresh the
/// numbers it shows. See [`supervision`].
pub fn status_hovered(wb: &mut Workbench) {
    supervision::status_hovered(wb);
}

/// Stop every server (blocking, bounded). Call at application exit only.
pub fn shutdown(wb: &mut Workbench) {
    let rc = rc(wb);
    let m = rc.borrow_mut().manager.take();
    if let Some(mut m) = m {
        m.shutdown_blocking(Duration::from_millis(1000));
    }
}

// ---------------------------------------------------------------------------- docs

/// Workspace root used for `path` (the open folder if it contains the file, else its directory).
pub(crate) fn root_for(wb: &Workbench, path: &HostPath) -> HostPath {
    if let Some(root) = wb.workspace.as_ref().map(|w| &w.root)
        && path.starts_with(root)
    {
        return root.clone();
    }
    path.parent().unwrap_or_else(|| path.clone())
}

/// Code from `path` may run (trust): locally `trust::code_allowed`; on a remote host only
/// inside the open folder when it is trusted (loose remote files never get a server).
fn host_code_allowed(wb: &Workbench, path: &HostPath) -> bool {
    match path {
        HostPath::Local(p) => crate::trust::code_allowed(p),
        HostPath::Remote(_) => wb.workspace.as_ref().is_some_and(|w| path.starts_with(&w.root)) && wb.is_trusted(),
    }
}

/// Open / close / re-open documents so the servers mirror `wb.docs`.
fn reconcile(wb: &mut Workbench) {
    // Agent Mode starts no language server: the documents the
    // agent service preloads stay without one. `reconcile_needed` stays set, so the first
    // reconcile after Open in Editor sees every document.
    if wb.mode == crate::agent_mode::WindowMode::Agent {
        return;
    }
    let rc = rc(wb);
    let mut s = rc.borrow_mut();
    if !s.enabled || s.manager.is_none() {
        return;
    }
    // Closed or changed (Save As, language mode) documents.
    let mut to_close: Vec<DocId> = Vec::new();
    for (id, t) in &s.docs {
        match wb.docs.get(*id) {
            None => to_close.push(*id),
            Some(d) => {
                let path_ok = d.host_path().is_some_and(|p| p == t.path);
                if !path_ok || d.language.id != t.language_id {
                    to_close.push(*id);
                }
            }
        }
    }
    for id in to_close {
        if let Some(t) = s.docs.remove(&id)
            && let Some(m) = s.manager.as_mut()
        {
            m.did_close(&t.uri);
        }
    }
    let ids = wb.docs.ids();
    for id in ids {
        if s.docs.contains_key(&id) {
            continue;
        }
        let Some(d) = wb.docs.get(id) else { continue };
        if !d.is_ready() || d.is_virtual() {
            continue;
        }
        let Some(path) = d.host_path() else { continue };
        // A document of another host (a local file in a remote window) gets no server here.
        if path.is_remote() != s.manager.as_ref().is_some_and(Mgr::is_remote) {
            continue;
        }
        let lang = d.language.id;
        if s.skipped.get(&id).is_some_and(|(l, p)| l == lang && *p == path) {
            continue;
        }
        let Some(uri) = backend::uri_of(&path) else { continue };
        let root = root_for(wb, &path);
        // Only languages with a server need a trust decision.
        if s.manager.as_ref().and_then(|m| m.key_for(lang, &root)).is_none() {
            s.skipped.insert(id, (lang.to_string(), path));
            continue;
        }
        // Trust is a property of the location: both the document's folder and the server
        // root must be trusted (the open folder's cached decision for its own root).
        let root_ok = match &wb.workspace {
            Some(ws) if ws.root == root => wb.is_trusted(),
            _ => host_code_allowed(wb, &root),
        };
        // Rule 6: a server rooted at a folder that CONTAINS a folder recorded untrusted
        // would read that folder (build scripts, proc macros of its crates): refused.
        if root_ok && let Some(bad) = root.as_local().and_then(crate::trust::untrusted_inside) {
            s.log_line(format!(
                "no language server for {}: the server root {} contains the untrusted folder {}",
                path.display(),
                root.display(),
                bad.display()
            ));
            s.skipped.insert(id, (lang.to_string(), path));
            s.restricted_inside.insert(id, bad.clone());
            s.restricted.insert(id, HostPath::Local(bad));
            continue;
        }
        if !root_ok || !host_code_allowed(wb, &path) {
            let folder = if root_ok { path.parent().unwrap_or_else(|| root.clone()) } else { root.clone() };
            s.log_line(format!("no language server for {}: {} is not trusted", path.display(), folder.display()));
            s.skipped.insert(id, (lang.to_string(), path));
            s.restricted.insert(id, folder);
            continue;
        }
        let text = d.buffer.text();
        let key = s.manager.as_mut().and_then(|m| m.did_open(&root, &uri, lang, 1, &text));
        let Some(key) = key else {
            s.skipped.insert(id, (lang.to_string(), path));
            continue;
        };
        let norm = normalize_uri_str(uri.as_str());
        s.servers.entry(key.clone()).or_default();
        let mut t = TrackedDoc {
            uri,
            norm: norm.clone(),
            path,
            language_id: lang.to_string(),
            version: 1,
            server: key,
            diags: Vec::new(),
            synced: d.buffer.version(),
        };
        if let Some(f) = s.files.get(&norm) {
            t.diags = f.items.iter().map(|x| state::DocDiag::from_lsp(x, &d.buffer)).collect();
        }
        s.docs.insert(id, t);
        if let Some(dir) = d.path().and_then(std::path::Path::parent)
            && !s.watchers.is_empty()
            && s.watched_dirs.insert(dir.to_path_buf())
            && let Some(w) = &s.fs_watcher
        {
            w.watch_dir(dir);
        }
    }
    s.reconcile_needed = false;
}

// ---------------------------------------------------------------------------- wake

/// Drain server events, run due timers, keep documents in sync. Called on every wake.
/// Returns whether anything VISIBLE changed (log lines nobody is looking at, progress
/// updates that leave the status text alone and identical diagnostics are not).
pub fn wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let rc = rc(wb);
    if !rc.borrow().installed {
        return false;
    }
    let mut redraw = nav::drain_clicks(wb, cx);
    {
        let mut s = rc.borrow_mut();
        s.root = wb.workspace.as_ref().map(|w| w.root.clone());
        if s.colors.theme_name != wb.theme.name {
            s.colors = diagnostics::Colors::from_theme(&wb.theme);
        }
    }
    // A remote window: the manager belongs to one connection. A (re)connect (or the first
    // connect) makes a new one; the trust roots follow the open folder's decision.
    if wb.host.is_remote() {
        let generation = wb.host.generation();
        let (stale, missing) = {
            let s = rc.borrow();
            let gen_of = s.manager.as_ref().and_then(|m| match m {
                Mgr::Remote(r) => Some(r.generation),
                Mgr::Local(_) => None,
            });
            (gen_of.is_some_and(|g| g != generation) || s.manager.as_ref().is_some_and(|m| !m.is_remote()), s.manager.is_none())
        };
        if (stale || missing) && wb.host.conn().is_some() {
            stop_all(wb, "remote host (re)connected");
        } else if let Some(m) = rc.borrow_mut().manager.as_mut() {
            send_remote_trust(wb, m);
        }
    }
    reconcile(wb);
    let events = {
        let mut s = rc.borrow_mut();
        s.manager.as_mut().map(|m| m.poll()).unwrap_or_default()
    };
    for ev in events {
        redraw |= handle_manager_event(wb, cx, ev);
    }
    // Resource supervision: after `poll` (which can itself decide a kill or an idle stop).
    redraw |= supervision::drain(wb);
    redraw |= edits::lightbulb_after_input(wb, cx);
    redraw |= run_due(wb, cx);
    status::update(wb);
    redraw
}

fn srv_entry<'a>(s: &'a mut LspState, key: &ServerKey) -> &'a mut SrvState {
    s.servers.entry(key.clone()).or_default()
}

/// Returns whether the event can have changed something on screen. Status-bar changes
/// (server state, progress text, counts) are detected separately by the workbench.
fn handle_manager_event(wb: &mut Workbench, cx: &mut Cx, ev: ManagerEvent) -> bool {
    let rc = rc(wb);
    let log_only = crate::output::is_showing(wb);
    let mut visible = match &ev {
        ManagerEvent::ServerStarted { restart: true, .. } => true, // drops that server's diagnostics
        ManagerEvent::ServerStarted { .. } | ManagerEvent::ServerRestarting { .. } => log_only,
        _ => true,
    };
    match ev {
        ManagerEvent::ServerStarted { server, restart, documents } => {
            let mut s = rc.borrow_mut();
            let e = srv_entry(&mut s, &server);
            e.status = SrvStatus::Starting;
            e.caps = None;
            e.progress.clear();
            e.warned = None;
            e.cpu_hint = None;
            e.usage = None;
            drop(s);
            supervision::server_started(wb, &server);
            let mut s = rc.borrow_mut();
            s.log_line(format!("[{}] server started{}", server.language_id, if restart { " (restart)" } else { "" }));
            if restart {
                // The old process's diagnostics are stale until the new one republishes.
                let before = s.files.len();
                s.files.retain(|_, f| f.server.as_ref() != Some(&server));
                for t in s.docs.values_mut().filter(|t| t.server == server) {
                    t.diags.clear();
                }
                let _ = before;
                s.problems_version += 1;
                for uri in documents {
                    let norm = normalize_uri_str(uri.as_str());
                    let Some(id) = s.doc_by_norm(&norm) else { continue };
                    let Some(d) = wb.docs.get(id) else { continue };
                    let (lang, version) = match s.docs.get(&id) {
                        Some(t) => (t.language_id.clone(), t.version),
                        None => continue,
                    };
                    let text = d.buffer.text();
                    let bv = d.buffer.version();
                    if let Some(m) = s.manager.as_mut() {
                        m.did_open(&server.root, &uri, &lang, version, &text);
                    }
                    if let Some(t) = s.docs.get_mut(&id) {
                        t.synced = bv;
                    }
                }
            }
        }
        ManagerEvent::ServerNotInstalled { server, command } => {
            let first = {
                let mut s = rc.borrow_mut();
                let e = srv_entry(&mut s, &server);
                e.status = SrvStatus::NotInstalled;
                e.command = command.clone();
                s.log_line(format!("[{}] language server `{command}` is not installed", server.language_id));
                s.notified_missing.insert(server.language_id.clone())
            };
            let name = wb.docs.registry.by_id(&server.language_id).map(|l| l.name).unwrap_or("this language");
            // A server Ferrum can install is offered instead: on this computer, or on the host
            // the window is connected to (folders that may start it only).
            // gopls is built by the user's Go, where there is one.
            let offered = if command == gopls::COMMAND {
                gopls::missing(wb, &server, name)
            } else {
                let installable = supervision::installable(wb, &server).then(|| supervision::installable_command(wb, &server, &command)).flatten();
                installable.is_some_and(|c| crate::components::language_servers::missing(wb, name, &c))
            };
            if first && !offered {
                let remote = wb.host.is_remote().then(|| wb.host.label());
                let how = nav::install_hint(&server.language_id, remote.as_deref()).unwrap_or_else(|| "Install it".into());
                wb.notify(Level::Info, &format!("No language server for {name}: `{command}` was not found. {how}, or set \"ferrum.lsp.servers\"."));
            }
        }
        ManagerEvent::ServerRefused { server, command, reason } => {
            let first = {
                let mut s = rc.borrow_mut();
                let e = srv_entry(&mut s, &server);
                e.status = SrvStatus::Refused;
                e.command = command.clone();
                s.log_line(format!("[{}] refusing to start `{command}`: {reason}", server.language_id));
                s.notified_missing.insert(format!("refused:{}", server.language_id))
            };
            if first {
                wb.notify(Level::Warning, &format!("Language server `{command}` was not started: {reason}."));
            }
        }
        ManagerEvent::ServerCannotRun { server, command, reason } => {
            {
                let mut s = rc.borrow_mut();
                let e = srv_entry(&mut s, &server);
                e.status = SrvStatus::NotInstalled;
                e.command = command.clone();
                s.log_line(format!("[{}] the installed `{command}` cannot run: {reason}", server.language_id));
            }
            crate::components::language_servers::cannot_run(wb, &command, &reason);
        }
        ManagerEvent::ServerRestarting { server, attempt, delay } => {
            let mut s = rc.borrow_mut();
            srv_entry(&mut s, &server).status = SrvStatus::Restarting;
            s.log_line(format!("[{}] server crashed; restart #{attempt} in {delay:?}", server.language_id));
            for p in s.servers.values_mut() {
                p.progress.clear();
            }
        }
        ManagerEvent::ServerFailed { server, reason } => {
            {
                let mut s = rc.borrow_mut();
                srv_entry(&mut s, &server).status = SrvStatus::Failed;
                s.log_line(format!("[{}] server failed: {reason}", server.language_id));
            }
            wb.notify(Level::Error, &format!("The {} language server crashed too often and was stopped.", server.language_id));
        }
        ManagerEvent::Lsp { server, event } => visible = handle_lsp_event(wb, cx, server, event),
    }
    visible
}

fn handle_lsp_event(wb: &mut Workbench, cx: &mut Cx, server: ServerKey, event: LspEvent) -> bool {
    let rc = rc(wb);
    let log_only = crate::output::is_showing(wb);
    let mut visible = match &event {
        // Log lines matter only while the Output panel shows them; progress only through
        // the status text (the workbench compares the status bar after every wake).
        LspEvent::LogMessage { .. } | LspEvent::Error(_) | LspEvent::ServerExited { .. } => log_only,
        LspEvent::Progress { .. }
        | LspEvent::WatchedFilesRegistered { .. }
        | LspEvent::WatchedFilesUnregistered { .. }
        | LspEvent::RefreshRequested { .. }
        | LspEvent::Diagnostics { .. } => false,
        _ => true,
    };
    match event {
        LspEvent::Initialized { capabilities, server_info } => {
            let mut s = rc.borrow_mut();
            let e = srv_entry(&mut s, &server);
            e.status = SrvStatus::Ready;
            e.caps = Some(std::sync::Arc::new(*capabilities));
            if let Some(i) = server_info {
                e.name = i.name;
            }
            let name = e.name.clone();
            s.log_line(format!("[{}] initialized {name}", server.language_id));
            // Watch directories of open documents once the server is up (for watched-file registrations).
            s.reconcile_needed = true;
        }
        LspEvent::Response { id, method, result } => {
            let p = rc.borrow_mut().pending.remove(&id);
            match p {
                Some(p) => on_response(wb, cx, &server, p, result),
                None => log::trace!("lsp: unsolicited response {method} {id:?}"),
            }
        }
        LspEvent::Cancelled { id, .. } => {
            rc.borrow_mut().pending.remove(&id);
        }
        LspEvent::Diagnostics { uri, diagnostics, .. } => {
            visible = diagnostics::publish(wb, &uri, diagnostics, Some(server.clone()));
        }
        LspEvent::ShowMessage { typ, message } => {
            let level = match typ {
                MessageType::ERROR => Level::Error,
                MessageType::WARNING => Level::Warning,
                _ => Level::Info,
            };
            rc.borrow_mut().log_line(format!("[{}] {message}", server.language_id));
            wb.notify(level, &message);
            visible = true;
        }
        LspEvent::LogMessage { typ, message } => {
            let t = match typ {
                MessageType::ERROR => "error",
                MessageType::WARNING => "warn",
                MessageType::INFO => "info",
                _ => "log",
            };
            rc.borrow_mut().log_line(format!("[{}] {t}: {message}", server.language_id));
        }
        LspEvent::Progress { token, update } => {
            let mut s = rc.borrow_mut();
            let e = srv_entry(&mut s, &server);
            match update {
                ProgressUpdate::Begin { title, message, percentage, .. } => {
                    e.progress.insert(token, Progress { title, message, percentage });
                }
                ProgressUpdate::Report { message, percentage, .. } => {
                    let p = e.progress.entry(token).or_default();
                    if message.is_some() {
                        p.message = message;
                    }
                    if percentage.is_some() {
                        p.percentage = percentage;
                    }
                }
                ProgressUpdate::End { .. } => {
                    e.progress.remove(&token);
                }
            }
        }
        LspEvent::ApplyEdit { request, label, edit } => {
            // Answered once the edit is complete (resource operations run on a worker);
            // `applied: false` on a version mismatch, refusal or cancel.
            edits::apply_workspace_edit(wb, cx, &edit, label.as_deref(), None, Some((server.clone(), request)));
        }
        LspEvent::ShowMessageRequest { request, params } => {
            {
                let s = rc.borrow();
                if let Some(c) = s.manager.as_ref().and_then(|m| m.client(&server)) {
                    c.respond_show_message(&request, None);
                }
            }
            wb.notify(Level::Info, &params.message);
        }
        LspEvent::WatchedFilesRegistered { id, watchers } => {
            let globs: Vec<String> = watchers
                .iter()
                .map(|w| match &w.glob_pattern {
                    ferrum_lsp::lsp_types::GlobPattern::String(s) => s.clone(),
                    ferrum_lsp::lsp_types::GlobPattern::Relative(r) => r.pattern.clone(),
                })
                .collect();
            let mut s = rc.borrow_mut();
            s.watchers.insert((server.clone(), id), globs);
            if let (Some(w), Some(root)) = (s.fs_watcher.clone(), wb.workspace.as_ref().and_then(|w| w.local_root()).filter(|_| !server.root.is_remote()))
                && s.watched_dirs.insert(root.clone())
            {
                w.watch_dir(&root);
            }
            s.reconcile_needed = true;
        }
        LspEvent::WatchedFilesUnregistered { id } => {
            rc.borrow_mut().watchers.remove(&(server.clone(), id));
        }
        LspEvent::RefreshRequested { .. } => {}
        LspEvent::Error(msg) => {
            log::warn!("lsp[{}]: {msg}", server.language_id);
            rc.borrow_mut().log_line(format!("[{}] error: {msg}", server.language_id));
        }
        LspEvent::ServerExited { code, expected } => {
            let mut s = rc.borrow_mut();
            s.log_line(format!("[{}] server exited (code {code:?}, expected {expected})", server.language_id));
            if expected {
                srv_entry(&mut s, &server).status = SrvStatus::Stopped;
            }
            // Requests of the dead server are answered with errors by the client.
        }
    }
    visible
}

fn on_response(
    wb: &mut Workbench,
    cx: &mut Cx,
    server: &ServerKey,
    p: Pending,
    result: Result<Value, ferrum_lsp::ResponseError>,
) {
    let result = match result {
        Ok(v) => v,
        Err(e) => {
            if e.code != ferrum_lsp::error_codes::REQUEST_CANCELLED && e.code != ferrum_lsp::error_codes::CONTENT_MODIFIED {
                rc(wb).borrow_mut().log_line(format!("[{}] request failed: {e}", server.language_id));
                match &p {
                    Pending::Rename { .. } | Pending::PrepareRename { .. } => wb.notify(Level::Info, &e.message),
                    Pending::Format { doc, save_after: true, .. } => edits::finish_pending_save(wb, cx, *doc),
                    Pending::FoldingRange { doc, .. } => wb.fold_lsp_failed(*doc),
                    _ => {}
                }
            } else if let Pending::Format { doc, save_after: true, .. } = &p {
                edits::finish_pending_save(wb, cx, *doc);
            } else if let Pending::FoldingRange { doc, .. } = &p
                && let Some(e) = wb.folding.docs.get_mut(doc)
            {
                e.requested = None;
            }
            return;
        }
    };
    match p {
        Pending::Completion { .. } | Pending::CompletionResolve { .. } => completion::on_response(wb, cx, p, result),
        Pending::Hover { .. } => hover::on_response(wb, cx, p, result),
        Pending::Signature { .. } => signature::on_response(wb, cx, p, result),
        Pending::Goto { .. } | Pending::References | Pending::DocSymbols { .. } | Pending::WorkspaceSymbols { .. } => {
            nav::on_response(wb, cx, p, result)
        }
        Pending::PrepareRename { .. }
        | Pending::Rename { .. }
        | Pending::Format { .. }
        | Pending::CodeActions { .. }
        | Pending::CodeActionResolve { .. }
        | Pending::ExecuteCommand => edits::on_response(wb, cx, p, result),
        Pending::FoldingRange { doc, buf } => {
            folding::on_response(wb, doc, buf, &result);
            cx.request_redraw();
        }
    }
}

/// Deadlines (debounces, hover rest, format-on-save timeout) that have passed.
fn run_due(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let now = Instant::now();
    let mut did = completion::run_due(wb, cx, now);
    did |= hover::run_due(wb, cx, now);
    did |= signature::run_due(wb, cx, now);
    did |= edits::run_due(wb, cx, now);
    did
}

/// `workspace/didChangeWatchedFiles`: the file events the workbench's single watcher
/// delivered (the LSP adds directories to that watcher, it no longer owns an inotify
/// instance of its own).
pub fn fs_events(wb: &Workbench, events: &[ferrum_workspace::FsEvent]) {
    let rc = rc(wb);
    let Ok(s) = rc.try_borrow() else { return };
    if events.is_empty() || s.watchers.is_empty() {
        return;
    }
    let mut by_server: std::collections::HashMap<ServerKey, Vec<(Uri, u32)>> = Default::default();
    for ev in events {
        let kind = match ev.kind {
            ferrum_workspace::watcher::FsEventKind::Created | ferrum_workspace::watcher::FsEventKind::Renamed => 1,
            ferrum_workspace::watcher::FsEventKind::Modified => 2,
            ferrum_workspace::watcher::FsEventKind::Removed => 3,
        };
        let Ok(uri) = path_to_uri(&ev.path) else { continue };
        for ((key, _), globs) in &s.watchers {
            let Some(kroot) = key.root.as_local() else { continue };
            let rel = ev.path.strip_prefix(kroot).unwrap_or(&ev.path).to_string_lossy().into_owned();
            if globs.iter().any(|g| glob_match(g, &rel) || glob_match(g, &ev.path.to_string_lossy())) {
                by_server.entry(key.clone()).or_default().push((uri.clone(), kind));
            }
        }
    }
    for (key, changes) in by_server {
        if let Some(c) = s.manager.as_ref().and_then(|m| m.client(&key)) {
            c.did_change_watched_files(&changes);
        }
    }
}

/// Minimal glob matcher for watcher patterns: `**`, `*`, `?`, `{a,b}`.
pub fn glob_match(pat: &str, path: &str) -> bool {
    if let (Some(a), Some(b)) = (pat.find('{'), pat.find('}'))
        && a < b
    {
        let (pre, rest) = pat.split_at(a);
        let alts = &rest[1..b - a];
        let post = &rest[b - a + 1..];
        return alts.split(',').any(|alt| glob_match(&format!("{pre}{alt}{post}"), path));
    }
    fn go(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (None, Some(_)) => false,
            (Some(b'*'), _) if p.get(1) == Some(&b'*') => {
                let rest = if p.get(2) == Some(&b'/') { &p[3..] } else { &p[2..] };
                (0..=s.len()).any(|i| (i == 0 || s[i - 1] == b'/') && go(rest, &s[i..])) || go(rest, s)
            }
            (Some(b'*'), _) => (0..=s.len()).take_while(|&i| i == 0 || s[i - 1] != b'/').any(|i| go(&p[1..], &s[i..])),
            (Some(b'?'), Some(c)) if *c != b'/' => go(&p[1..], &s[1..]),
            (Some(a), Some(b)) if a == b => go(&p[1..], &s[1..]),
            _ => false,
        }
    }
    go(pat.as_bytes(), path.as_bytes())
}

// ---------------------------------------------------------------------------- input hooks

/// Called after every input event and timer (workbench `after_event`): completion
/// filtering / triggering, signature help, snippet session, hover dismissal, lightbulb.
pub fn after_event(wb: &mut Workbench, cx: &mut Cx) {
    let t0 = Instant::now();
    let rc = rc(wb);
    let Ok(s) = rc.try_borrow() else { return };
    if !s.installed {
        return;
    }
    drop(s);
    dismiss_foreign_overlays(wb, &rc);
    let active = wb.active_doc_view().map(|(d, v)| (d.id, v.sels.primary().head, d.buffer.version()));
    // "No definition found" stays until the caret moves
    let shown = rc.borrow().status_msg;
    if let Some(at) = shown
        && at != active
    {
        rc.borrow_mut().status_msg = None;
        wb.status.remove(nav::STATUS_ID);
    }
    let (changed, typed, moved) = {
        let mut s = rc.borrow_mut();
        let ch = std::mem::take(&mut s.change);
        let changed = ch.doc.is_some() && ch.doc == active.map(|a| a.0);
        let moved = s.last_caret != active;
        s.last_caret = active;
        (changed, if changed { ch.typed } else { None }, moved)
    };
    // The status item follows the active document: refresh it when that changes (a closed
    // or switched tab must not keep showing the previous document's server until some
    // unrelated wake).
    let active_id = active.map(|a| a.0);
    let doc_changed = {
        let mut s = rc.borrow_mut();
        let c = s.status_doc != Some(active_id);
        s.status_doc = Some(active_id);
        c
    };
    if doc_changed {
        status::update(wb);
    }
    if changed || moved {
        completion::after_input(wb, cx, changed, typed.as_deref());
        signature::after_input(wb, cx, changed, typed.as_deref());
        snippet::after_input(wb);
        hover::after_input(wb, changed);
        edits::lightbulb_after_input(wb, cx);
    }
    let mut s = rc.borrow_mut();
    let el = t0.elapsed() + std::mem::take(&mut s.perf.current);
    if changed {
        let ms = el.as_secs_f64() * 1000.0;
        s.perf.samples.push(ms);
        if s.perf.samples.len() > 5000 {
            s.perf.samples.remove(0);
        }
    }
}

/// Close the keyboard-driven widgets (completion, rename box, hover, signature help) that no
/// longer belong to where input goes: another document is active, or focus moved to the
/// find widget, quick input, a dialog or another part. A rename box is cancelled, a snippet
/// session of another document is dropped.
fn dismiss_foreign_overlays(wb: &mut Workbench, rc: &Rc<RefCell<LspState>>) {
    let active = wb.active_doc_id();
    let find_focused = wb.active_view().is_some_and(|v| v.find.focus != crate::editor::find::FindFocus::None);
    let focus_ok = wb.focus == crate::workbench::Focus::Editor && wb.quick.is_none() && wb.modal.is_none() && !find_focused;
    let Ok(mut s) = rc.try_borrow_mut() else { return };
    let belongs = |d: DocId| focus_ok && Some(d) == active;
    if s.completion.as_ref().is_some_and(|c| !belongs(c.doc)) {
        s.completion = None;
    }
    if s.rename.as_ref().is_some_and(|r| !belongs(r.doc)) {
        s.rename = None;
    }
    if s.signature.as_ref().is_some_and(|g| !belongs(g.doc)) {
        s.signature = None;
    }
    if s.hover.as_ref().is_some_and(|h| !belongs(h.doc)) {
        s.hover = None;
    }
    if s.snippet.as_ref().is_some_and(|n| Some(n.doc) != active) {
        s.snippet = None;
    }
}

/// Mouse routing for LSP widgets (overlay clicks / scrolling, hover on rest, ctrl+hover
/// links, ctrl+click go to definition, lightbulb clicks). Returns true if consumed.
pub fn mouse_event(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    {
        let rc = rc(wb);
        let Ok(s) = rc.try_borrow() else { return false };
        if !s.installed {
            return false;
        }
    }
    if completion::mouse_event(wb, ev, cx) {
        return true;
    }
    if hover::mouse_event(wb, ev, cx) {
        return true;
    }
    if edits::mouse_event(wb, ev, cx) {
        return true;
    }
    nav::mouse_event(wb, ev, cx)
}

// ---------------------------------------------------------------------------- helpers

/// Save pipeline `will_save` hook: with `editor.formatOnSave` (trust-aware setting) and a
/// formatting server for `doc`, request formatting and return true; the pipeline resumes
/// (`Workbench::resume_save`) when the edits arrive or after the bounded wait.
pub fn format_on_save(wb: &mut Workbench, cx: &mut Cx, doc: DocId) -> bool {
    if !rc(wb).borrow().installed {
        return false;
    }
    edits::format_before_save(wb, cx, doc)
}

/// The active document's tracked info: (doc id, uri, version, server key).
pub(crate) fn active_tracked(wb: &Workbench) -> Option<(DocId, Uri, i32, ServerKey)> {
    let id = wb.active_doc_id()?;
    let s = wb.lsp.0.borrow();
    let t = s.docs.get(&id)?;
    Some((id, t.uri.clone(), t.version, t.server.clone()))
}

/// LSP position of a byte offset in `doc`.
pub(crate) fn lsp_pos(wb: &Workbench, doc: DocId, off: usize) -> Option<ferrum_lsp::lsp_types::Position> {
    let d = wb.docs.get(doc)?;
    let (l, c) = d.buffer.offset_to_lsp(off);
    Some(ferrum_lsp::lsp_types::Position::new(l, c))
}

/// Send a request through the active document's client and remember what to do with it.
pub(crate) fn request(
    wb: &Workbench,
    doc: DocId,
    p: Pending,
    send: impl FnOnce(&backend::Client<'_>) -> ferrum_lsp::RequestId,
) -> Option<ferrum_lsp::RequestId> {
    let rc = rc(wb);
    let mut s = rc.borrow_mut();
    let id = {
        let c = s.client_for_doc(doc)?;
        send(&c)
    };
    s.pending.insert(id, p);
    Some(id)
}

/// Does the server of `doc` advertise a capability? (`f` inspects the capabilities.)
pub(crate) fn has_cap(wb: &Workbench, doc: DocId, f: impl FnOnce(&ferrum_lsp::lsp_types::ServerCapabilities) -> bool) -> bool {
    wb.lsp.0.borrow().caps_for_doc(doc).is_some_and(|c| f(&c))
}

/// Tell the user nothing can be done (no server / not supported).
pub(crate) fn no_provider(wb: &mut Workbench, what: &str) {
    let has_doc = wb.active_doc_id().is_some_and(|id| wb.lsp.0.borrow().docs.contains_key(&id));
    if has_doc {
        wb.notify(Level::Info, &format!("No {what} provider is available for this file."));
    } else {
        wb.notify(Level::Info, &format!("No language server is running for this file ({what})."));
    }
}

/// JSON for scripted tests (`dump-state` → `/lsp`).
/// How many language servers this window runs (dump-state `/agentMode/services`).
pub fn server_count(wb: &Workbench) -> usize {
    wb.lsp.0.try_borrow().map(|s| s.servers.len()).unwrap_or(0)
}

pub fn dump_state(wb: &Workbench) -> Value {
    let Ok(s) = wb.lsp.0.try_borrow() else { return Value::Null };
    if !s.installed {
        return Value::Null;
    }
    let (e, w, i) = s.counts();
    let mut docs = Vec::new();
    for (id, t) in &s.docs {
        let text = wb.docs.get(*id).map(|d| d.buffer.text());
        docs.push(json!({
            "uri": t.uri.as_str(),
            "version": t.version,
            "synced": t.synced,
            "language": t.language_id,
            "diagnostics": t.diags.len(),
            "text": text,
        }));
    }
    docs.sort_by(|a, b| a["uri"].as_str().cmp(&b["uri"].as_str()));
    let servers: Vec<Value> = s
        .servers
        .iter()
        .map(|(k, v)| {
            json!({
                "language": k.language_id,
                "status": format!("{:?}", v.status),
                "name": v.name,
                "command": v.command,
                "limits": s.manager.as_ref().map(|m| limits::describe(&m.limits_for_server(k))),
                "progress": v.progress.values().map(|p| json!({"title": p.title, "percentage": p.percentage})).collect::<Vec<_>>(),
            })
        })
        .collect();
    let mut restricted: Vec<String> =
        s.restricted.keys().filter_map(|id| wb.docs.get(*id)).filter_map(|d| d.host_path().map(|p| p.display())).collect();
    restricted.sort();
    let mut server_roots: Vec<String> = s.servers.keys().map(|k| k.root.display()).collect();
    server_roots.sort();
    let mut perf = s.perf.samples.clone();
    perf.sort_by(|a, b| a.total_cmp(b));
    let q = |f: f64| if perf.is_empty() { 0.0 } else { perf[((perf.len() - 1) as f64 * f).round() as usize] };
    json!({
        "enabled": s.enabled,
        "manager": s.manager.is_some(),
        "docs": docs,
        "servers": servers,
        "gopls": gopls::dump(wb),
        "diagnostics": { "errors": e, "warnings": w, "infos": i, "files": s.files.len() },
        "completion": completion::dump(&s),
        "hover": hover::dump(&s),
        "signature": signature::dump(&s),
        "snippet": snippet::dump(&s),
        "rename": s.rename.as_ref().map(|r| json!({"text": r.input.text()})),
        "codeActions": s.code_actions.iter().filter_map(|a| a.get("title").and_then(Value::as_str)).collect::<Vec<_>>(),
        "lightbulb": s.lightbulb.map(|(_, row, _)| row + 1),
        "openedUrl": s.opened_url,
        "clickRequests": s.click_requests,
        "link": s.link.as_ref().and_then(|(d, r)| wb.docs.get(*d).map(|doc| doc.buffer.slice(r.clone()).into_owned())),
        "nav": { "back": s.nav.back.len(), "forward": s.nav.forward.len() },
        "pendingSaves": s.pending_saves.len(),
        "pendingRequests": s.pending.len(),
        "editJobs": s.edit_jobs.len(),
        "activeTracked": wb.active_doc_id().is_some_and(|id| s.docs.contains_key(&id)),
        "restricted": restricted,
        "serverRoots": server_roots,
        "workspaceKeys": s.settings_json.workspace_keys,
        "workspaceKeysOutside": s.settings_json.outside_paths,
        "limits": s.limits.as_ref().map(|l| json!({
            "default": limits::describe(&l.default),
            "perLanguage": l.per_language.iter().map(|(k, v)| (k.clone(), limits::describe(v))).collect::<serde_json::Map<String, Value>>(),
        })),
        "supervision": {
            "sampler": s.manager.as_ref().map(|m| { let t = m.supervision_stats(); json!({ "samples": t.samples, "wakes": t.wakes, "passes": t.passes, "registered": t.registered, "thread": t.thread_running }) }),
            "usageReads": s.usage_reads,
            "badges": s.servers.iter().map(|(k, v)| (k.language_id.clone(), json!({ "warned": v.warned, "cpu": v.cpu_hint }))).collect::<serde_json::Map<String, Value>>(),
        },
        "problems": problems::dump(wb, &s),
        "perf": { "keystrokes": perf.len(), "median_ms": q(0.5), "p95_ms": q(0.95), "max_ms": perf.last().copied().unwrap_or(0.0) },
        "log": s.log.iter().rev().take(40).rev().cloned().collect::<Vec<_>>(),
    })
}

//! Agent Mode: the same window as a chat-first window. The mode
//! decides the layout (the chat is the window; no editor, activity bar, panel or status
//! bar on screen) and which services exist: the workspace's tree, finder and git are
//! dormant variants that own no thread, no watch and no process; no language server and
//! no per-document tree-sitter run; the leftover-journal scan waits for the editor.
//!
//! "Open in Editor" switches this window to the IDE on the same folder (the services wake
//! in a fixed order) and back (they stop again). The agent service is never
//! touched by a switch: the same connection, session, turn, cards and queue.
//!
//! The mode, the dormant services, the chat-only window and the switch.
//! `scratch`: the private folder of a chat without a project.
//! `nav`: the navigation and the chat list.
//! `pane`: the side pane and the sign-in task sheet.
//! `firstrun`: the startup choice and the first-run page; `pages`: Customize and Settings in
//! the centre; `commands`: the command and keybinding filter.

pub mod attach;
pub mod commands;
pub mod firstrun;
pub mod layout;
pub mod light;
pub mod nav;
pub mod pages;
pub mod pane;
pub mod projects;
pub mod scratch;

use crate::host::HostPath;
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;

pub const OPEN_IN_EDITOR: &str = "ferrum.mode.openInEditor";
pub const SWITCH_TO_AGENT: &str = "ferrum.mode.agent";
/// The context key of `when` clauses.
pub const CONTEXT_KEY: &str = "ferrumAgentMode";
/// The notice of a refused switch back while a collaboration session runs.
pub const COLLAB_REFUSAL: &str = "End the session before switching to Agent Mode";

/// The window's mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowMode {
    #[default]
    Ide,
    Agent,
}

impl WindowMode {
    pub fn name(self) -> &'static str {
        match self {
            WindowMode::Ide => "ide",
            WindowMode::Agent => "agent",
        }
    }
}

/// What the last mode switch cost the UI thread (dump-state `/agentMode/lastSwitch`).
#[derive(Clone, Copy, Debug)]
pub struct SwitchCost {
    pub to: WindowMode,
    /// UI-thread CPU time of the switch event, ns (`None` where the platform cannot tell).
    pub cpu_ns: Option<u64>,
    pub wall_us: u64,
}

#[derive(Default)]
pub struct State {
    /// Folders whose IDE session (tabs, expanded folders, layout) was restored in this
    /// window: restored once, on the first Open in Editor.
    pub restored: HashSet<HostPath>,
    /// The leftover-journal scan ran in this process.
    pub journal_scanned: bool,
    /// A file named on the command line (`ferrum --agent FILE`): opened on Open in Editor.
    pub pending_file: Option<PathBuf>,
    pub last_switch: Option<SwitchCost>,
    /// Switches in this window (both directions).
    pub switches: u32,
    /// The navigation.
    pub nav: nav::Nav,
    /// The side pane and the sign-in sheet.
    pub pane: pane::Pane,
    /// The first-run page while it is on screen.
    pub first_run: Option<firstrun::FirstRun>,
    /// The page in the centre.
    pub pages: pages::Pages,
    /// The remote `@` pick.
    pub attach: attach::Attach,
}

/// Is `wb` in Agent Mode?
pub fn is_agent(wb: &Workbench) -> bool {
    wb.mode == WindowMode::Agent
}

/// The commands of Agent Mode. Only the first-run commands are core: the
/// rest belong to Agents ([`register_agents`], run by `features::install`).
pub fn register(wb: &mut Workbench) {
    firstrun::register(wb);
}

/// Agent Mode's own registrations: they belong to Agents, so they are made inside the feature's
/// command scope (`features::install`), at start-up with Agents on or when it is switched on.
pub fn register_agents(wb: &mut Workbench) {
    use crate::commands::Command;
    let c = &mut wb.commands;
    c.register(
        Command::new(OPEN_IN_EDITOR, "Open in Editor", |wb, cx, args| {
            let file = args.get("file").and_then(Value::as_str).map(PathBuf::from);
            open_in_editor(wb, cx, file);
        })
        .category("Ferrum"),
    );
    c.register(Command::new(SWITCH_TO_AGENT, "Switch to Agent Mode", |wb, cx, _| enter_agent(wb, cx)).category("Ferrum"));
    nav::register(wb);
    pane::register(wb);
    projects::register(wb);
}

/// Agent Mode's start-up instead of `open_start_paths`: with a
/// path, its folder is opened light (a file: its folder, the file opened on Open in
/// Editor); a remote folder connects as usual and opens light; without either the chat
/// shows the existing "Open a folder" state. Nothing else is restored.
pub fn start(wb: &mut Workbench, cx: &mut Cx) {
    // No per-document tree-sitter in Agent Mode.
    wb.docs.set_syntax_enabled(false);
    if let Some(r) = wb.start.remote.clone() {
        wb.switch_host_now(cx, crate::host::ui::HostTarget::Remote(r.authority, r.folder));
    } else {
        let mut folder: Option<PathBuf> = None;
        for a in wb.start.paths.clone() {
            let (p, _) = crate::workbench::parse_path_arg(&a);
            if p.is_dir() {
                folder.get_or_insert(p);
            } else if p.is_file() && folder.is_none() {
                folder = p.parent().map(std::path::Path::to_path_buf);
                wb.am.pending_file = Some(p);
            }
        }
        if let Some(f) = folder {
            wb.open_folder(cx, &f, false);
        } else if wb.start.paths.is_empty() {
            restore_last(wb, cx);
        }
    }
    show_chat(wb, cx);
}

/// A start without a path: the chat an Agent Mode window last showed (`Index::last`), its
/// project opened light and its transcript read from the agent's store; nothing is started.
/// None, or its folder is gone: a new chat.
fn restore_last(wb: &mut Workbench, cx: &mut Cx) {
    let Some((key, agent, id)) = crate::agent::history::index(wb).last.clone() else { return };
    let Some(path) = std::path::Path::new(&key).is_absolute().then(|| PathBuf::from(&key)).filter(|p| p.is_dir()) else { return };
    let entry = crate::agent::history::index(wb).entries.iter().find(|e| e.folder == key && e.agent == agent && e.id == id).cloned();
    wb.open_folder(cx, &path, false);
    if wb.workspace.as_ref().and_then(|w| w.local_root()).is_none_or(|r| !ferrum_platform::paths::eq(&r, &path)) {
        return;
    }
    crate::agent::history::skip_reopen(wb);
    let s = ferrum_agent::history::Summary {
        agent,
        agent_name: None,
        id,
        title: entry.as_ref().map(|e| e.renamed.clone().unwrap_or_else(|| e.title.clone())).unwrap_or_default(),
        created_ms: entry.as_ref().map_or(0, |e| e.created_ms),
        updated_ms: entry.as_ref().map_or(0, |e| e.updated_ms),
        messages: entry.as_ref().and_then(|e| e.messages),
    };
    crate::agent::history::open_past(wb, cx, s);
}

/// Wake: Agent Mode's own work in progress (a first message held while its scratch folder is
/// made on a remote host; the remote `@` pick's answers). Free when nothing waits.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let mut changed = scratch::on_wake(wb, cx);
    changed |= attach::on_wake(wb);
    changed
}

/// The chat fills the window and has the keyboard.
fn show_chat(wb: &mut Workbench, cx: &mut Cx) {
    crate::agent::open_chat(wb, cx);
}

/// Start the leftover-journal scan once per process (`Workbench::new` in the IDE; the
/// first Open in Editor in Agent Mode).
pub fn start_journal_scan(wb: &mut Workbench) {
    if wb.am.journal_scanned || wb.start.model.is_some() {
        return;
    }
    wb.am.journal_scanned = true;
    let w = wb.waker.clone();
    wb.journal.start_scan(w);
}

fn cpu_now() -> Option<u64> {
    ferrum_platform::process::thread_cpu_ns()
}

fn note_switch(wb: &mut Workbench, to: WindowMode, cpu0: Option<u64>, t0: std::time::Instant) {
    let cpu_ns = cpu0.zip(cpu_now()).map(|(a, b)| b.saturating_sub(a));
    wb.am.last_switch = Some(SwitchCost { to, cpu_ns, wall_us: t0.elapsed().as_micros() as u64 });
    wb.am.switches += 1;
    log::info!("window switched to {} ({:?} UI-thread CPU)", to.name(), cpu_ns.map(std::time::Duration::from_nanos));
}

/// "Open in Editor": this window becomes the IDE on the
/// chat's folder. Each step is the existing code path, called once, nothing blocks: the
/// services start on their own threads and fill in as on a folder open. The agent
/// service is not touched. `file`: opened and focused after the session restore.
pub fn open_in_editor(wb: &mut Workbench, cx: &mut Cx, file: Option<PathBuf>) {
    if wb.mode != WindowMode::Agent {
        if let Some(f) = file {
            wb.open_file(cx, &f, Default::default());
        }
        return;
    }
    let t0 = std::time::Instant::now();
    let cpu0 = cpu_now();
    // 1. Layout and focus: the chat is the Secondary Side Bar, visible, with the keyboard.
    wb.mode = WindowMode::Ide;
    // The Vault's hub may be attached again in the IDE.
    crate::vault::hub::refresh_attachments(wb);
    // 2-5. Settings layer, services, syntax, the language-server gate.
    light::wake(wb, cx);
    // 6. Leftover journals of a crash (deferred at start).
    start_journal_scan(wb);
    // 7. The folder's IDE session, once per folder in this window; then the named file.
    if let Some(root) = wb.workspace.as_ref().map(|w| w.root.clone())
        && wb.am.restored.insert(root.clone())
        && !wb.host.is_collab()
    {
        wb.load_ui_state_workspace();
        if root.is_remote() {
            wb.restore_remote_session(cx);
        } else {
            wb.restore_session(cx);
        }
    }
    keep_chat_shown(wb);
    // The IDE's OS title (Agent Mode's names the chat).
    let folder = wb.workspace.as_ref().and_then(|w| w.root.file_name());
    wb.set_window_title(cx, folder.as_deref());
    let file = file.or_else(|| wb.am.pending_file.take());
    match file {
        Some(f) => {
            wb.open_file(cx, &f, Default::default());
        }
        None => wb.focus_aux(cx),
    }
    wb.update_builtin_status();
    note_switch(wb, WindowMode::Ide, cpu0, t0);
    // The next wake starts what the open documents need (language servers, 4.4 step 5).
    (wb.waker)();
    cx.request_redraw();
}

/// Open in Editor on the file at `path` exactly (its bytes: a name that is not UTF-8 is
/// never handed on as a lossy string, which could name another file), opened through the folder's
/// host as the IDE opens a Review row's file (`hostfs::open_in_editor`). Not in Agent Mode: only
/// the file opens.
pub fn open_path_in_editor(wb: &mut Workbench, cx: &mut Cx, path: &std::path::Path, opts: crate::workbench::OpenOptions) {
    if wb.mode == WindowMode::Agent {
        open_in_editor(wb, cx, None);
    }
    if wb.mode == WindowMode::Ide {
        crate::agent::hostfs::open_in_editor(wb, cx, path, opts);
    }
}

/// The chat stays on screen across a switch: the Secondary Side Bar shows it.
fn keep_chat_shown(wb: &mut Workbench) {
    if let Some(i) = wb.aux.index_of(crate::agent::VIEW_ID)
        && wb.aux.active_id() != Some(crate::agent::review::REVIEW_ID)
    {
        wb.aux.active = i;
    }
    wb.aux.visible = true;
}

/// "Switch to Agent Mode": the session is saved, language servers
/// stop, the tree, finder and git become dormant (their threads end, their watches are
/// released), syntax threads end, clean documents without a tab that the agent service
/// does not keep are closed. Dirty documents stay open (the journal protects them);
/// terminals keep running, hidden. The agent service is not touched.
pub fn enter_agent(wb: &mut Workbench, cx: &mut Cx) {
    if wb.mode == WindowMode::Agent {
        show_chat(wb, cx);
        return;
    }
    if wb.collab.host.is_some() || wb.collab.guest.is_some() || wb.host.is_collab() {
        wb.notify(crate::notify::Level::Info, COLLAB_REFUSAL);
        return;
    }
    let t0 = std::time::Instant::now();
    let cpu0 = cpu_now();
    wb.save_session();
    light::sleep(wb, cx);
    wb.mode = WindowMode::Agent;
    // No Vault hub in Agent Mode: running connections lose it, their calls end.
    crate::vault::hub::refresh_attachments(wb);
    keep_chat_shown(wb);
    wb.menu_open = None;
    show_chat(wb, cx);
    wb.update_builtin_status();
    note_switch(wb, WindowMode::Agent, cpu0, t0);
    cx.request_redraw();
}

/// Unsaved documents and running terminals the hidden editor holds (the title bar's Open
/// in Editor button says so).
pub fn unsaved_count(wb: &Workbench) -> usize {
    wb.docs.iter().filter(|d| d.is_dirty()).count()
}

// ---------------------------------------------------------------------------- dump

/// dump-state `/agentMode`.
pub fn dump(wb: &mut Workbench) -> Value {
    let services = services(wb);
    let terminals = crate::terminal::running_count(wb);
    let nav = nav::dump(wb);
    let sheet = pane::dump_sheet(wb);
    let pane_v = pane::dump(wb);
    let pages = pages::dump(wb);
    json!({
        "page": pages["page"].clone(),
        "pages": pages,
        "nav": nav,
        "pane": pane_v,
        "sheet": sheet,
        "chatFill": "editor.background",
        "newWindows": wb.am.nav.new_windows,
        "services": services,
        "lastSwitch": wb.am.last_switch.map(|s| json!({ "to": s.to.name(), "cpuNs": s.cpu_ns, "wallUs": s.wall_us })),
        "switches": wb.am.switches,
        "attach": attach::dump(wb),
        "projects": projects::dump(wb),
        "titleBar": {
            "title": layout::title_text(wb),
            "navToggle": (wb.mode == WindowMode::Agent).then(|| { let r = layout::left_buttons(wb).0; json!([r.x, r.y, r.w, r.h]) }),
            "newChat": if wb.mode == WindowMode::Agent { layout::left_buttons(wb).1.map(|r| json!([r.x, r.y, r.w, r.h])) } else { None },
            "openInEditor": (wb.mode == WindowMode::Agent).then(|| json!({
                "rect": wb.layout_open_in_editor().map(|r| json!([r.x, r.y, r.w, r.h])),
                "unsaved": unsaved_count(wb),
                "terminals": terminals,
            })),
        },
    })
}

/// `/agentMode/services`: which workspace services exist.
pub fn services(wb: &mut Workbench) -> Value {
    let live = |d: Option<bool>| match d {
        None => Value::Null,
        Some(true) => Value::from("dormant"),
        Some(false) => Value::from("live"),
    };
    let terminals = crate::terminal::running_count(wb);
    let ws = wb.workspace.as_ref();
    let settings_layer = wb.settings.workspace_path().is_some() || wb.settings.workspace_layer_external().is_some();
    json!({
        "tree": live(ws.map(|w| w.tree.is_dormant())),
        "finder": live(ws.map(|w| w.finder.is_dormant())),
        "git": live(ws.map(|w| w.git.is_dormant())),
        "lsp": if wb.mode == WindowMode::Agent { "gated" } else { "live" },
        "lspServers": crate::lsp::server_count(wb),
        "syntax": wb.docs.syntax_enabled(),
        "syntaxThreads": wb.docs.syntax_handles(),
        "syntaxParked": wb.docs.syntax_parked(),
        "journalScan": wb.am.journal_scanned,
        "workspaceSettings": settings_layer,
        "terminals": terminals,
    })
}

/// `/process`: the process as the OS sees it. Linux reads
/// `/proc/self`; elsewhere `null`.
pub fn dump_process(wb: &Workbench) -> Value {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let field = |k: &str| status.lines().find_map(|l| l.strip_prefix(k)).and_then(|v| v.split_whitespace().next()).and_then(|v| v.parse::<u64>().ok());
        let mut names: Vec<String> = std::fs::read_dir("/proc/self/task")
            .map(|d| d.flatten().filter_map(|e| std::fs::read_to_string(e.path().join("comm")).ok()).map(|s| s.trim_end().to_string()).collect())
            .unwrap_or_default();
        names.sort();
        // utime + stime (fields 14 and 15 of a stat file, in clock ticks of 10 ms)
        let ticks_of = |stat: &str| {
            let after = stat.rsplit_once(')').map(|(_, r)| r).unwrap_or("");
            let f: Vec<&str> = after.split_whitespace().collect();
            f.get(11).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) + f.get(12).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0)
        };
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
        let ticks = ticks_of(&stat);
        // cutime + cstime (fields 16 and 17): the CPU of the children this process waited
        // for (a `git status`, a reaped agent), 8.2 "CPU of reaped children"
        let child_ticks = {
            let f: Vec<&str> = stat.rsplit_once(')').map(|(_, r)| r).unwrap_or("").split_whitespace().collect();
            f.get(13).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) + f.get(14).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0)
        };
        // CPU of the live threads by name (threads that ended are only in `cpuMs`)
        let mut thread_cpu = serde_json::Map::new();
        for e in std::fs::read_dir("/proc/self/task").into_iter().flatten().flatten() {
            let name = std::fs::read_to_string(e.path().join("comm")).unwrap_or_default().trim_end().to_string();
            let t = ticks_of(&std::fs::read_to_string(e.path().join("stat")).unwrap_or_default()) * 10;
            let prev = thread_cpu.get(&name).and_then(Value::as_u64).unwrap_or(0);
            thread_cpu.insert(name, json!(prev + t));
        }
        let inotify = std::fs::read_dir("/proc/self/fd")
            .map(|d| d.flatten().filter(|e| std::fs::read_link(e.path()).is_ok_and(|l| l.to_string_lossy().contains("inotify"))).count())
            .unwrap_or(0);
        // open sockets: descriptors whose link reads "socket:[inode]"
        let sockets = std::fs::read_dir("/proc/self/fd")
            .map(|d| d.flatten().filter(|e| std::fs::read_link(e.path()).is_ok_and(|l| l.to_string_lossy().starts_with("socket:"))).count())
            .unwrap_or(0);
        json!({
            "rssKb": field("VmRSS:"),
            // memory breakdown (the memory investigation): peak, heap/stack vs mapped files
            // (binary, fonts) vs shared memory, and the address space reserved
            "hwmKb": field("VmHWM:"),
            "rssAnonKb": field("RssAnon:"),
            "rssFileKb": field("RssFile:"),
            "rssShmemKb": field("RssShmem:"),
            "vmSizeKb": field("VmSize:"),
            "threads": names.len(),
            "threadNames": names,
            "children": children(),
            "cpuMs": ticks * 10,
            "childrenCpuMs": child_ticks * 10,
            "threadCpuMs": thread_cpu,
            "inotify": inotify,
            "sockets": sockets,
            "watches": wb.watcher.as_ref().map(|w| w.watch_count()),
            "uiPhasesUs": phases(),
            "harnessCpuMs": HARNESS_CPU_NS.load(std::sync::atomic::Ordering::Relaxed) / 1_000_000,
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = wb;
        Value::Null
    }
}

/// UI-thread CPU spent building the script driver's state dumps (`script.rs`).
pub static HARNESS_CPU_NS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    static PHASES: std::cell::RefCell<std::collections::BTreeMap<&'static str, u64>> = Default::default();
}

/// Cumulative UI-thread wall time by phase (dump-state `/process/uiPhasesUs`): each `mark`
/// charges the time since the previous mark to its name.
pub struct PhaseTimer(std::time::Instant);

impl Default for PhaseTimer {
    fn default() -> PhaseTimer {
        PhaseTimer::new()
    }
}

impl PhaseTimer {
    pub fn new() -> PhaseTimer {
        PhaseTimer(std::time::Instant::now())
    }

    pub fn mark(&mut self, name: &'static str) {
        let now = std::time::Instant::now();
        let us = now.duration_since(self.0).as_micros() as u64;
        self.0 = now;
        PHASES.with(|p| *p.borrow_mut().entry(name).or_default() += us);
    }
}

/// Charges the time until it drops to `name` (see `PhaseTimer`).
pub struct PhaseGuard(&'static str, PhaseTimer);

impl PhaseGuard {
    pub fn new(name: &'static str) -> PhaseGuard {
        PhaseGuard(name, PhaseTimer::new())
    }
}

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        self.1.mark(self.0);
    }
}

#[cfg(target_os = "linux")]
fn phases() -> Value {
    PHASES.with(|p| json!(p.borrow().clone()))
}

/// The names of this process's direct children (`/proc/<pid>/stat` with our pid as the
/// parent).
#[cfg(target_os = "linux")]
fn children() -> Vec<String> {
    let me = std::process::id().to_string();
    let mut out = Vec::new();
    let Ok(d) = std::fs::read_dir("/proc") else { return out };
    for e in d.flatten() {
        let name = e.file_name();
        let Some(n) = name.to_str() else { continue };
        if !n.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else { continue };
        let (Some(open), Some((head, rest))) = (stat.find('('), stat.rsplit_once(')')) else { continue };
        let comm = &head[open + 1..];
        if rest.split_whitespace().nth(1) == Some(me.as_str()) {
            out.push(comm.to_string());
        }
    }
    out.sort();
    out
}

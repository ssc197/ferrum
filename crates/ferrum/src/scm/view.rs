//! The Source Control side bar view: commit message box, Commit button and the
//! Merge / Staged / Changes lists, styled like the Explorer.

use super::{Op, Shared, letter, run_op, worktrees, worktrees_view};
use crate::host::HostPath;
use crate::host::services::{HostGitStatus, HostRepoState};
use crate::icons::{self, Icon};
use crate::keymap::ContextKeys;
use crate::modal::Modal;
use crate::notify::Level;
use crate::view_kit::{self, Glyph, TextArea};
use crate::workbench::views::SidebarView;
use crate::workbench::{OpenOptions, Workbench};
use ferrum_gfx::ui::{ScrollMetrics, Scrollbar};
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene, TextStyle};
use ferrum_workspace::git::GitStatusKind;
use serde_json::{Value, json};
use std::any::Any;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Merge,
    Staged,
    Changes,
}

impl Section {
    fn title(self) -> &'static str {
        match self {
            Section::Merge => "Merge Changes",
            Section::Staged => "Staged Changes",
            Section::Changes => "Changes",
        }
    }
    fn idx(self) -> usize {
        match self {
            Section::Merge => 0,
            Section::Staged => 1,
            Section::Changes => 2,
        }
    }
}

#[derive(Clone, Debug)]
struct Entry {
    path: HostPath,
    name: String,
    dir: String,
    kind: GitStatusKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Open,
    Stage,
    Unstage,
    Discard,
    StageAll,
    UnstageAll,
    DiscardAll,
}

impl Act {
    /// VS Code's titles of the row and section buttons (their tooltips).
    fn title(self) -> &'static str {
        match self {
            Act::Open => "Open File",
            Act::Stage => "Stage Changes",
            Act::Unstage => "Unstage Changes",
            Act::Discard => "Discard Changes",
            Act::StageAll => "Stage All Changes",
            Act::UnstageAll => "Unstage All Changes",
            Act::DiscardAll => "Discard All Changes",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum RowKind {
    Header(Section),
    File(Section, usize),
    /// The Worktrees section's header (collapsed by default).
    WtHeader,
    /// The clean-up button under the header (only while a row is safe to delete).
    WtFree,
    /// A worktree row: an index into `WtState.rows`, which can be stale after the rows
    /// change; every use goes through `get`.
    Wt(usize),
    /// The one line under the header: a message, or the scan in progress.
    WtNote,
}

/// A worktree row's actions (inline and in its context menu).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WtAct {
    DeleteCache,
    Delete,
    Unlock,
}

impl WtAct {
    fn command(self) -> &'static str {
        match self {
            WtAct::DeleteCache => "git.worktrees.deleteCache",
            WtAct::Delete => "git.worktrees.delete",
            WtAct::Unlock => "git.worktrees.unlock",
        }
    }
    fn title(self) -> &'static str {
        match self {
            WtAct::DeleteCache => "Delete Build Cache",
            WtAct::Delete => "Delete Worktree…",
            WtAct::Unlock => "Unlock Stale Lock",
        }
    }
    fn key(self) -> &'static str {
        match self {
            WtAct::DeleteCache => "deleteCache",
            WtAct::Delete => "delete",
            WtAct::Unlock => "unlock",
        }
    }
    /// The actions `a` allows, in their order on the row.
    fn of(a: worktrees_view::RowActions) -> Vec<WtAct> {
        [(a.delete_cache, WtAct::DeleteCache), (a.delete, WtAct::Delete), (a.unlock, WtAct::Unlock)].into_iter().filter(|(on, _)| *on).map(|(_, x)| x).collect()
    }
}

/// The worktree painted at list row `vi` (`painted`: list row and path of each worktree row
/// in the last paint), looked up again by its path in the current `rows`: its path and the
/// actions it offers now. A scan replaces the rows wholesale, so a list index alone could name
/// another worktree by the time a click arrives.
fn resolve_wt(
    painted: &[(usize, std::path::PathBuf)],
    vi: usize,
    rows: &[ferrum_workspace::git::worktrees::Row],
    sizes: &std::collections::HashMap<std::path::PathBuf, (Option<u64>, ferrum_workspace::disk_usage::Sizes)>,
) -> Option<(String, Vec<WtAct>)> {
    let (_, path) = painted.iter().find(|(v, _)| *v == vi)?;
    let row = rows.iter().find(|r| ferrum_platform::paths::eq(&r.path, path))?;
    let a = worktrees_view::row_actions(row, sizes.get(&row.path).map(|(_, z)| z));
    Some((row.path.display().to_string(), WtAct::of(a)))
}

/// The worktree row `i` (an index into `WtState.rows`): its path and the actions it offers.
fn wt_row_actions(s: &Shared, i: usize) -> Option<(String, Vec<WtAct>)> {
    let sh = s.borrow();
    let row = sh.wt.rows.get(i)?;
    let a = worktrees_view::row_actions(row, sh.wt.sizes.get(&row.path).map(|(_, z)| z));
    Some((row.path.display().to_string(), WtAct::of(a)))
}

/// A worktree row's context menu: its actions, then Copy Path and Reveal in File Manager.
fn wt_menu(path: &str, acts: &[WtAct]) -> Vec<crate::menu::MenuEntry> {
    use crate::menu::MenuEntry;
    let arg = json!({ "path": path });
    let mut v: Vec<MenuEntry> = acts.iter().map(|a| MenuEntry::with_args(a.title(), a.command(), arg.clone())).collect();
    if !v.is_empty() {
        v.push(MenuEntry::Separator);
    }
    v.push(MenuEntry::with_args("Copy Path", "copyFilePath", arg.clone()));
    v.push(MenuEntry::with_args("Reveal in File Manager", "revealFileInOS", arg));
    v
}

/// A hit inside the list: counts only where the list is.
fn in_list(h: &Hit) -> bool {
    matches!(h, Hit::Row(_) | Hit::RowAction(..) | Hit::WtRefresh | Hit::WtClean | Hit::WtFree | Hit::WtMore | Hit::WtRowAction(..))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Refresh,
    /// The "..." (More Actions) button of the view's header.
    More,
    /// The Worktrees header's Refresh button.
    WtRefresh,
    /// The collapsed Worktrees header's Clean Up Safe Worktrees icon (only while a row is Safe;
    /// the expanded section has [`Hit::WtFree`]).
    WtClean,
    /// The clean-up button under the Worktrees header.
    WtFree,
    /// The Worktrees header's "···" button (Prune Stale Entries).
    WtMore,
    /// A worktree row's inline action (the list row's index).
    WtRowAction(usize, WtAct),
    /// The Sync Changes / Publish Branch action button (in place of Commit).
    Action,
    Input,
    Commit,
    Init,
    Row(usize),
    RowAction(usize, Act),
    /// A button of the notice shown in place of the repository ([`Notice`]).
    Notice(NoticeAct),
}

impl Hit {
    /// The tooltip of an icon-only button, or of a button that says more in it (`None`: the hit
    /// has its own text, or is a row or a field). Exhaustive: a new hit must say whether it is an icon button.
    fn tip_text(self) -> Option<String> {
        Some(match self {
            Hit::Refresh => "Refresh".to_string(),
            Hit::More | Hit::WtMore => "More Actions...".to_string(),
            Hit::WtRefresh => "Refresh Worktrees".to_string(),
            Hit::WtClean => "Clean Up Safe Worktrees".to_string(),
            Hit::WtFree => "Delete the worktrees that are safe to delete (asks first)".to_string(),
            Hit::WtRowAction(_, a) => a.title().to_string(),
            Hit::RowAction(_, a) => a.title().to_string(),
            Hit::Action | Hit::Input | Hit::Commit | Hit::Init | Hit::Row(_) | Hit::Notice(_) => return None,
        })
    }

    /// The command a button runs, for the key in its tooltip.
    fn tip_command(self) -> Option<&'static str> {
        match self {
            Hit::Refresh => Some("git.refresh"),
            Hit::WtRefresh => Some("git.worktrees.refresh"),
            Hit::WtClean | Hit::WtFree => Some("git.worktrees.cleanSafe"),
            Hit::WtRowAction(_, a) => Some(a.command()),
            _ => None,
        }
    }
}

/// What the view shows while it has no repository state: loading, still loading on a slow
/// folder, or why git could not read the repository, with the ways out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub kind: &'static str,
    pub text: String,
    pub actions: Vec<NoticeAct>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeAct {
    ReopenWsl,
    Trust,
    Retry,
    Cancel,
}

impl NoticeAct {
    fn key(self) -> &'static str {
        match self {
            NoticeAct::ReopenWsl => "reopenWsl",
            NoticeAct::Trust => "trust",
            NoticeAct::Retry => "retry",
            NoticeAct::Cancel => "cancel",
        }
    }
    fn label(self) -> &'static str {
        match self {
            NoticeAct::ReopenWsl => "Reopen in WSL",
            NoticeAct::Trust => "Trust this repository for Git",
            NoticeAct::Retry => "Retry",
            NoticeAct::Cancel => "Cancel",
        }
    }
}

pub const LOADING: &str = "Loading repository…";
pub const LOADING_SLOW: &str = "Loading repository… (still reading; this folder is slow)";
pub const UNSAFE: &str =
    "Git refused to open this repository because the folder is owned by someone else (common for a WSL folder opened from Windows).";

/// The notice of a refused repository in a remote window (no Trust button: see [`notice`]).
pub fn unsafe_remote(path: &str) -> String {
    // Shell-quoted when it has anything but plain path characters (the user pastes it).
    let plain = !path.is_empty() && path.chars().all(|c| c.is_ascii_alphanumeric() || "/_.-+@:%".contains(c));
    let arg = if plain { path.to_string() } else { format!("'{}'", path.replace('\'', "'\\''")) };
    format!(
        "Git on the remote host refused to open this repository because the folder is owned by someone else. To allow it, run: git config --global --add safe.directory {arg} (on that host), then retry."
    )
}

/// The notice for the shared state (`None`: the repository is shown, or the folder has none).
/// `wsl`: the folder is a WSL folder opened from Windows (Reopen in WSL is offered).
pub fn notice(sh: &super::ScmShared, wsl: bool) -> Option<Notice> {
    use ferrum_workspace::git::RepoProblem;
    if sh.state.is_some() {
        return None;
    }
    let n = |kind, text: String, actions| Some(Notice { kind, text, actions });
    match &sh.problem {
        // A remote window: the owner check happened on the remote host, so the fix (adding the
        // folder to Git's safe.directory there) is made there too; the editor does not change
        // a remote Git configuration. Retry reads again once it is done.
        Some(RepoProblem::Unsafe { path }) if sh.remote => n("unsafe", unsafe_remote(path), vec![NoticeAct::Retry]),
        Some(RepoProblem::Unsafe { .. }) => {
            let mut a = Vec::new();
            if wsl {
                a.push(NoticeAct::ReopenWsl);
            }
            a.push(NoticeAct::Trust);
            // After the user fixed Git's configuration outside Ferrum (nothing else reloads).
            a.push(NoticeAct::Retry);
            n("unsafe", UNSAFE.into(), a)
        }
        Some(RepoProblem::GitMissing) => n("failed", "Git was not found. Install Git or add it to PATH, then retry.".into(), vec![NoticeAct::Retry]),
        Some(RepoProblem::Cancelled) => n("cancelled", "Reading the repository was cancelled.".into(), vec![NoticeAct::Retry]),
        Some(RepoProblem::Failed { message }) => {
            n("failed", format!("Git could not read this repository: {message}"), vec![NoticeAct::Retry])
        }
        None if sh.is_repo == Some(false) => None,
        None if sh.slow => n("slow", LOADING_SLOW.into(), vec![NoticeAct::Cancel]),
        None => n("loading", LOADING.into(), Vec::new()),
    }
}

/// `text` broken into lines no wider than `w`.
fn wrap(cx: &mut Cx, text: &str, w: f32, size: f32) -> Vec<String> {
    let mut line = String::new();
    let mut lines = Vec::new();
    for word in text.split(' ') {
        let t = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if text_w(cx, &t, size) > w && !line.is_empty() {
            lines.push(std::mem::take(&mut line));
            line = word.to_string();
        } else {
            line = t;
        }
    }
    lines.push(line);
    lines
}

/// The folder "Trust this repository for Git" would add to the LOCAL global Git configuration:
/// only for a local refusal. A remote window's refusal is fixed on the remote host; a stale
/// Trust hit of an earlier paint never writes a remote path into this machine's config.
fn trust_path(problem: Option<&ferrum_workspace::git::RepoProblem>, remote: bool) -> Option<String> {
    match problem {
        _ if remote => None,
        Some(ferrum_workspace::git::RepoProblem::Unsafe { path }) => Some(path.clone()),
        _ => None,
    }
}

/// "Trust this repository for Git": only after the user confirms a dialog that names the path
/// and says it changes the global Git configuration.
fn confirm_trust(wb: &mut Workbench, shared: &Shared) {
    let Some(path) = trust_path(shared.borrow().problem.as_ref(), shared.borrow().remote) else { return };
    let what = crate::pathfmt::escape(&format!("Trust '{path}' for Git?"));
    let detail = crate::pathfmt::escape(&format!(
        "This runs 'git config --global --add safe.directory {path}', which changes your global Git configuration: Git will then open this repository although the folder is owned by someone else. Only do this for a folder you trust."
    ));
    let sh = shared.clone();
    wb.show_modal(Modal::new(&what, &detail, &["Trust for Git", "Cancel"], 1, move |_wb, _cx, c| {
        if c == 0 {
            let p = path.clone();
            sh.borrow_mut().jobs.spawn("safe-directory", move || super::jobs::safe_directory(p));
        }
    }));
}

pub struct ScmView {
    s: Shared,
    msg: TextArea,
    scroll: f32,
    row_h: f32,
    list_rect: Rect,
    hits: Vec<(Rect, Hit)>,
    hover: Option<Hit>,
    groups: [Vec<Entry>; 3],
    groups_for: Option<Arc<HostRepoState>>,
    collapsed: [bool; 3],
    rows: Vec<RowKind>,
    /// Height of the static "No changes." line above the rows (0 when a list has a file).
    lead: f32,
    /// `ys[i]` is the top of row `i`, `ys[rows.len()]` the content height (rows differ in
    /// height: a worktree takes two lines).
    ys: Vec<f32>,
    /// The window has the Worktrees section (a git service that is not Agent Mode's).
    wt_on: bool,
    selected: Option<usize>,
    focused: bool,
    list_focus: bool,
    scrollbar: Scrollbar,
    seen_commit_seq: u64,
    /// The worktree rows of the last paint: (list row, path).
    painted_wt: Vec<(usize, std::path::PathBuf)>,
    /// The folder is a WSL folder opened from Windows (as of the last paint).
    wsl: bool,
}

fn build_groups(st: Option<&HostRepoState>) -> [Vec<Entry>; 3] {
    let mut groups: [Vec<Entry>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    let Some(st) = st else { return groups };
    let mut paths: Vec<_> = st.statuses.iter().collect();
    paths.sort_by(|a, b| a.0.cmp(b.0));
    for (p, s) in paths {
        let (name, dir) = rel_dir(&st.root, p);
        let mut push = |sec: Section, kind: GitStatusKind| {
            groups[sec.idx()].push(Entry { path: p.clone(), name: name.clone(), dir: dir.clone(), kind });
        };
        match s.kind {
            GitStatusKind::Ignored => {}
            GitStatusKind::Conflicted => push(Section::Merge, GitStatusKind::Conflicted),
            _ => {
                if let Some(k) = s.index {
                    push(Section::Staged, k);
                }
                if let Some(k) = s.worktree {
                    push(Section::Changes, k);
                }
            }
        }
    }
    groups
}

fn rel_dir(root: &HostPath, p: &HostPath) -> (String, String) {
    let rel = p.relative_to(root).unwrap_or_else(|| p.display());
    match rel.rfind('/') {
        Some(i) => (rel[i + 1..].to_string(), rel[..i].to_string()),
        None => (rel, String::new()),
    }
}

impl ScmView {
    pub fn new(s: Shared) -> ScmView {
        ScmView {
            s,
            msg: TextArea::new(),
            scroll: 0.0,
            row_h: 22.0,
            list_rect: Rect::ZERO,
            hits: Vec::new(),
            hover: None,
            groups: [Vec::new(), Vec::new(), Vec::new()],
            groups_for: None,
            collapsed: [false; 3],
            rows: Vec::new(),
            ys: vec![0.0],
            lead: 0.0,
            wt_on: false,
            selected: None,
            focused: false,
            list_focus: false,
            scrollbar: Scrollbar::vertical(),
            seen_commit_seq: 0,
            painted_wt: Vec::new(),
            wsl: false,
        }
    }

    fn rebuild(&mut self) {
        let st = self.s.borrow().state.clone();
        let same = match (&st, &self.groups_for) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.groups = build_groups(st.as_deref());
            self.groups_for = st;
        }
        self.rows.clear();
        // "No changes." is static text above the rows, not a row: it cannot be selected.
        self.lead = if self.groups.iter().all(|g| g.is_empty()) { self.row_h } else { 0.0 };
        for sec in [Section::Merge, Section::Staged, Section::Changes] {
            let g = &self.groups[sec.idx()];
            if g.is_empty() {
                continue;
            }
            self.rows.push(RowKind::Header(sec));
            if !self.collapsed[sec.idx()] {
                for i in 0..g.len() {
                    self.rows.push(RowKind::File(sec, i));
                }
            }
        }
        if self.wt_on {
            self.rows.push(RowKind::WtHeader);
            let sh = self.s.borrow();
            if sh.wt.expanded {
                if sh.wt.rows.is_empty() {
                    if worktrees::note_text(&sh.wt).is_some() {
                        self.rows.push(RowKind::WtNote);
                    }
                } else {
                    if sh.wt.rows.iter().any(worktrees_view::is_clean_candidate) {
                        self.rows.push(RowKind::WtFree);
                    }
                    self.rows.extend((0..sh.wt.rows.len()).map(RowKind::Wt));
                }
            }
        }
        self.ys.clear();
        let mut y = self.lead;
        for k in &self.rows {
            self.ys.push(y);
            y += self.height_of(*k);
        }
        self.ys.push(y);
        if let Some(i) = self.selected
            && i >= self.rows.len()
        {
            self.selected = self.rows.len().checked_sub(1);
        }
    }

    fn height_of(&self, k: RowKind) -> f32 {
        match k {
            RowKind::Wt(_) => self.row_h * 2.0,
            // The button is as high as a row, with a little air above and below.
            RowKind::WtFree => (self.row_h * 1.3).round(),
            _ => self.row_h,
        }
    }

    fn content_h(&self) -> f32 {
        self.ys.last().copied().unwrap_or(0.0)
    }

    /// Rows that touch `scroll .. scroll + h`, with one row of overscan.
    fn visible(&self, scroll: f32, h: f32) -> std::ops::Range<usize> {
        let n = self.rows.len();
        let first = self.ys[..n].partition_point(|&y| y <= scroll).saturating_sub(1);
        let last = self.ys[..n].partition_point(|&y| y < scroll + h);
        first.saturating_sub(1)..(last + 1).min(n)
    }

    /// The Worktrees header was clicked (or Enter / an arrow key): expand or collapse. The
    /// first expansion with nothing listed scans, like Show Worktrees, and so does an
    /// expansion after a light scan (its rows are not judged).
    fn set_wt_expanded(&mut self, wb: &mut Workbench, on: bool) {
        let scan = {
            let mut sh = self.s.borrow_mut();
            sh.wt.expanded = on;
            on && ((sh.wt.rows.is_empty() && sh.wt.busy.is_none() && sh.wt.scans == 0) || sh.wt.stale)
        };
        if scan {
            worktrees::scan_now(wb, &self.s);
        }
        self.rebuild();
    }

    fn entry(&self, sec: Section, i: usize) -> Option<&Entry> {
        self.groups[sec.idx()].get(i)
    }

    fn do_act(&mut self, wb: &mut Workbench, cx: &mut Cx, row: usize, act: Act) {
        let Some(kind) = self.rows.get(row).copied() else { return };
        let (sec, file) = match kind {
            RowKind::Header(s) => (s, None),
            RowKind::File(s, i) => (s, self.entry(s, i).cloned()),
            _ => return,
        };
        let all: Vec<HostPath> = self.groups[sec.idx()].iter().map(|e| e.path.clone()).collect();
        // "Staged Changes" only unstages (never touches the working tree).
        if sec == Section::Staged && matches!(act, Act::Discard | Act::DiscardAll) {
            return;
        }
        match (act, file) {
            (Act::Open, Some(e)) => {
                wb.open_host_file(cx, &e.path, OpenOptions { preview: false, focus: true, ..Default::default() });
            }
            (Act::Stage, Some(e)) => spawn_stage(wb, &self.s, vec![e.path]),
            (Act::Unstage, Some(e)) => spawn_unstage(wb, &self.s, vec![e.path]),
            (Act::StageAll, _) => spawn_stage(wb, &self.s, all),
            (Act::UnstageAll, _) => spawn_unstage(wb, &self.s, all),
            (Act::Discard, Some(e)) => {
                let what = format!("Are you sure you want to discard changes in '{}'?", e.name);
                confirm_discard(wb, &self.s, &what, vec![e.path], e.kind == GitStatusKind::Untracked);
            }
            (Act::DiscardAll, _) => {
                let what = format!("Are you sure you want to discard ALL changes in {} file(s)?", all.len());
                let untracked = self.groups[sec.idx()].iter().any(|e| e.kind == GitStatusKind::Untracked);
                confirm_discard(wb, &self.s, &what, all, untracked);
            }
            _ => {}
        }
    }

    fn open_diff_row(&mut self, wb: &mut Workbench, row: usize) {
        if let Some(RowKind::File(sec, i)) = self.rows.get(row).copied()
            && let Some(p) = self.entry(sec, i).map(|e| e.path.clone())
        {
            // VS Code: a Staged Changes row shows HEAD against the index, "file (Index)"
            if sec == Section::Staged {
                run_op(wb, &self.s, Op::DiffStaged(p));
            } else {
                request_diff(wb, &self.s, &p);
            }
        }
    }

    fn activate(&mut self, wb: &mut Workbench, cx: &mut Cx) {
        let Some(row) = self.selected else { return };
        match self.rows.get(row).copied() {
            Some(RowKind::Header(s)) => {
                self.collapsed[s.idx()] = !self.collapsed[s.idx()];
                self.rebuild();
            }
            Some(RowKind::File(..)) => {
                self.open_diff_row(wb, row);
                let _ = cx;
            }
            Some(RowKind::WtHeader) => {
                let on = !self.s.borrow().wt.expanded;
                self.set_wt_expanded(wb, on);
            }
            Some(RowKind::WtFree) => {
                wb.run_command(cx, "git.worktrees.cleanSafe", &Value::Null);
            }
            // The worktree actions come with their commands.
            Some(RowKind::Wt(_) | RowKind::WtNote) | None => {}
        }
    }

    fn move_selection(&mut self, d: i64) {
        if self.rows.is_empty() {
            return;
        }
        let cur = self.selected.map(|i| i as i64).unwrap_or(-1);
        let n = (cur + d).clamp(0, self.rows.len() as i64 - 1) as usize;
        self.selected = Some(n);
        let vh = self.list_rect.h.max(self.row_h);
        let (top, bottom) = (self.ys[n], self.ys[n + 1]);
        self.scroll = if top < self.scroll {
            top
        } else if bottom > self.scroll + vh {
            (bottom - vh).max(0.0)
        } else {
            self.scroll
        };
    }

    pub(crate) fn shared(&self) -> Shared {
        self.s.clone()
    }

    /// Called when the view is (re)shown: focus the commit message box.
    pub fn focus_input(&mut self) {
        self.set_input_focus(true);
    }

    fn set_input_focus(&mut self, on: bool) {
        self.msg.set_focused(on);
        self.list_focus = !on;
    }

    fn try_commit(&mut self, wb: &mut Workbench, cx: &mut Cx) {
        let msg = self.msg.text().trim().to_string();
        commit(wb, cx, &self.s, &msg, &self.groups[Section::Staged.idx()], &self.groups[Section::Changes.idx()], &self.groups[Section::Merge.idx()]);
    }

    fn branch_label(&self) -> (String, u32, u32) {
        let sh = self.s.borrow();
        match &sh.state {
            Some(st) => (
                st.branch
                    .name
                    .clone()
                    .or_else(|| st.branch.oid.as_ref().map(|o| o.chars().take(8).collect()))
                    .unwrap_or_else(|| "HEAD".into()),
                st.branch.ahead,
                st.branch.behind,
            ),
            None => (String::new(), 0, 0),
        }
    }
}

/// Confirm discarding the *unstaged* changes of `paths` (staged changes are kept; only
/// untracked files are removed, to the trash).
pub fn confirm_discard(wb: &mut Workbench, shared: &Shared, what: &str, paths: Vec<HostPath>, has_untracked: bool) {
    let detail = if has_untracked {
        "Unstaged changes are lost (staged changes are kept). Untracked files are moved to the trash."
    } else {
        "Unstaged changes are lost; staged changes are kept. This is irreversible."
    };
    let sh = shared.clone();
    let what = crate::pathfmt::escape(what);
    wb.show_modal(
        Modal::new(&what, detail, &["Discard Changes", "Cancel"], 1, move |wb, _cx, c| {
            if c == 0 {
                run_op(wb, &sh, Op::Discard(paths));
            }
        })
        .irreversible(0),
    );
}

pub fn spawn_stage(wb: &mut Workbench, shared: &Shared, paths: Vec<HostPath>) {
    run_op(wb, shared, Op::Stage(paths));
}

pub fn spawn_unstage(wb: &mut Workbench, shared: &Shared, paths: Vec<HostPath>) {
    run_op(wb, shared, Op::Unstage(paths));
}

pub fn request_diff(wb: &mut Workbench, shared: &Shared, path: &HostPath) {
    run_op(wb, shared, Op::Diff(path.clone()));
}

fn state_paths(shared: &Shared, f: impl Fn(&HostGitStatus) -> bool) -> Vec<HostPath> {
    let sh = shared.borrow();
    sh.state
        .as_ref()
        .map(|st| st.statuses.iter().filter(|(_, s)| s.kind != GitStatusKind::Ignored && f(s)).map(|(p, _)| p.clone()).collect())
        .unwrap_or_default()
}

pub fn stage_all(wb: &mut Workbench, _cx: &mut Cx, shared: &Shared) {
    let p = state_paths(shared, |s| s.worktree.is_some() || s.kind == GitStatusKind::Conflicted);
    spawn_stage(wb, shared, p);
}

pub fn unstage_all(wb: &mut Workbench, _cx: &mut Cx, shared: &Shared) {
    let p = state_paths(shared, |s| s.index.is_some());
    spawn_unstage(wb, shared, p);
}

/// Commit the index (or offer to stage everything first, like VS Code's smart commit).
fn commit(wb: &mut Workbench, cx: &mut Cx, shared: &Shared, msg: &str, staged: &[Entry], changes: &[Entry], merge: &[Entry]) {
    if msg.is_empty() {
        wb.notify(Level::Warning, "Please provide a commit message.");
        return;
    }
    if !merge.is_empty() {
        wb.notify(Level::Warning, "Resolve merge conflicts before committing.");
        return;
    }
    let msg = msg.to_string();
    let (trusted, shown) = {
        let s = shared.borrow();
        (s.trusted, s.trust_note_shown)
    };
    let run = {
        let sh = shared.clone();
        move |wb: &mut Workbench, stage_first: Vec<HostPath>| {
            let trusted = sh.borrow().trusted;
            if !trusted && !sh.borrow().trust_note_shown {
                sh.borrow_mut().trust_note_shown = true;
                wb.notify(
                    Level::Info,
                    "Git hooks are disabled because this folder is not trusted. Run 'Workspaces: Manage Workspace Trust' to trust the folder and enable them.",
                );
            }
            run_op(wb, &sh, Op::Commit { message: msg, stage_first });
        }
    };
    let _ = (trusted, shown);
    if staged.is_empty() {
        if changes.is_empty() {
            wb.notify(Level::Info, "There are no changes to commit.");
            return;
        }
        // Smart commit stages TRACKED changes only (untracked files are never committed
        // implicitly, like VS Code's `git.smartCommitChanges: tracked`). Cancel is the default.
        let paths: Vec<HostPath> = changes.iter().filter(|e| e.kind != GitStatusKind::Untracked).map(|e| e.path.clone()).collect();
        let untracked = changes.len() - paths.len();
        if paths.is_empty() {
            wb.notify(Level::Info, "There are no staged changes to commit (only untracked files: stage them first).");
            return;
        }
        let n = paths.len();
        let detail = format!(
            "Stage the {n} changed tracked file{} and commit them directly?{}",
            if n == 1 { "" } else { "s" },
            if untracked > 0 {
                format!(" {untracked} untracked file{} will not be included.", if untracked == 1 { "" } else { "s" })
            } else {
                String::new()
            }
        );
        wb.show_modal(Modal::new(
            "There are no staged changes to commit.",
            &detail,
            &[&format!("Stage {n} and Commit"), "Cancel"],
            1,
            move |wb, _cx, c| {
                if c == 0 {
                    run(wb, paths);
                }
            },
        ));
        cx.request_redraw();
        return;
    }
    run(wb, Vec::new());
}

/// `git.commit` command: commit with the message currently typed in the view.
pub fn commit_from_command(wb: &mut Workbench, cx: &mut Cx, shared: &Shared) {
    let sh = shared.clone();
    crate::workbench::views::with_sidebar_of::<ScmView, _>(wb, super::SCM_VIEW_ID, |v, wb| {
        v.rebuild();
        v.try_commit(wb, cx);
    });
    let _ = sh;
}

fn text_w(cx: &mut Cx, s: &str, size: f32) -> f32 {
    cx.text().shape(s, FontId::UI, size, ferrum_gfx::Color::WHITE).width()
}

impl SidebarView for ScmView {
    fn id(&self) -> &'static str {
        super::SCM_VIEW_ID
    }
    fn title(&self) -> String {
        "Source Control".into()
    }
    fn icon(&self) -> Icon {
        Icon::SourceControl
    }
    fn badge(&self) -> Option<u32> {
        let n = self.s.borrow().status_count();
        (n > 0).then_some(n as u32)
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn on_focus(&mut self, _wb: &mut Workbench, focused: bool) {
        self.focused = focused;
        if focused {
            if !self.list_focus {
                self.msg.set_focused(true);
            }
        } else {
            self.msg.set_focused(false);
        }
    }

    fn context_keys(&self, focused: bool, keys: &mut ContextKeys) {
        keys.set("scmViewletVisible", true);
        if focused {
            keys.set("scmFocus", true);
            if self.msg.is_focused() {
                keys.set("inputFocus", true);
                keys.set("scmInputFocus", true);
            } else {
                keys.set("scmListFocus", true);
            }
        }
    }

    fn on_wake(&mut self, _wb: &mut Workbench, _cx: &mut Cx) -> bool {
        let seq = self.s.borrow().commit_ok_seq;
        if seq != self.seen_commit_seq {
            self.seen_commit_seq = seq;
            self.msg.set_text("");
        }
        false
    }

    fn tooltip_at(&mut self, wb: &Workbench, pos: Point) -> Option<crate::tooltip::Target> {
        // the topmost icon button under the pointer; a button of the list only where the list shows
        let (r, h) = self.hits.iter().rev().find(|(r, h)| r.contains(pos) && (!in_list(h) || self.list_rect.contains(pos)))?;
        let t = h.tip_text()?;
        let t = match h.tip_command() {
            Some(c) => wb.tip_with_key(&t, c),
            None => t,
        };
        Some(crate::tooltip::Target::new(*r, t, crate::tooltip::Place::Below))
    }

    fn dump_state(&self) -> Value {
        let sh = self.s.borrow();
        let groups = build_groups(sh.state.as_deref());
        let list = |g: &Vec<Entry>| -> Vec<Value> {
            g.iter().map(|e| json!({ "path": e.path.display(), "status": letter(e.kind) })).collect()
        };
        let gutter: Vec<Value> = sh
            .docs
            .values()
            .map(|d| {
                json!({
                    "path": d.path.display(),
                    "hunks": d.hunks.iter().map(|h| json!({
                        "kind": format!("{:?}", h.kind),
                        "newStart": h.new_start, "newLines": h.new_lines,
                        "oldStart": h.old_start, "oldLines": h.old_lines,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        let rows: Vec<Value> = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let r = [self.list_rect.x, self.list_rect.y + self.ys[i] - self.scroll, self.list_rect.w, self.ys[i + 1] - self.ys[i]];
                json!({ "kind": format!("{k:?}"), "rect": r })
            })
            .collect();
        // The Worktrees section's buttons as last painted ("cleanUp", "more", "refresh",
        // "freeUp", "delete:<row>" … with the index into `/scm/worktrees/rows`).
        let mut wt_hits = serde_json::Map::new();
        for (r, h) in &self.hits {
            let key = match *h {
                Hit::WtClean => "cleanUp".to_string(),
                Hit::WtFree => "freeUp".to_string(),
                Hit::WtMore => "more".to_string(),
                Hit::WtRefresh => "refresh".to_string(),
                Hit::WtRowAction(vi, a) => match self.rows.get(vi) {
                    Some(RowKind::Wt(i)) => format!("{}:{i}", a.key()),
                    _ => continue,
                },
                _ => continue,
            };
            wt_hits.insert(key, json!([r.x, r.y, r.w, r.h]));
        }
        json!({
            // every icon-only button as last painted, with its tooltip
            "tips": self.hits.iter().filter(|(r, h)| !in_list(h) || self.list_rect.intersects(r)).filter_map(|(r, h)| Some(json!({"tip": h.tip_text()?, "rect": [r.x, r.y, r.w, r.h]}))).collect::<Vec<_>>(),
            "wtHits": wt_hits,
            "listRows": rows,
            "selected": self.selected,
            "repo": sh.is_repo,
            // What the view shows in place of the repository, and its buttons as last painted.
            "notice": notice(&sh, self.wsl).map(|n| json!({ "kind": n.kind, "text": n.text, "actions": n.actions.iter().map(|a| a.key()).collect::<Vec<_>>() })),
            "noticeHits": self.hits.iter().filter_map(|(r, h)| match h {
                Hit::Notice(a) => Some((a.key().to_string(), json!([r.x, r.y, r.w, r.h]))),
                _ => None,
            }).collect::<serde_json::Map<_, _>>(),
            "branch": sh.state.as_ref().and_then(|s| s.branch.name.clone()),
            "trusted": sh.trusted,
            "message": self.msg.text(),
            "merge": list(&groups[0]),
            "staged": list(&groups[1]),
            "changes": list(&groups[2]),
            "badge": sh.status_count(),
            "gutter": gutter,
            "busy": sh.jobs.in_flight,
            "sync": super::sync::dump(&sh),
            "diffDocs": sh.diffs.len(),
            "decorations": sh.deco.iter().filter_map(|(p, (k, agg))| {
                let rel = sh.state.as_ref().and_then(|s| p.relative_to(&s.root))?;
                Some((rel, if *agg { "dot".to_string() } else { letter(*k).to_string() }))
            }).collect::<std::collections::BTreeMap<_, _>>(),
        })
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
        self.focused = focused;
        self.row_h = wb.m.row_h;
        self.wt_on = wb.workspace.as_ref().is_some_and(|w| !w.git.is_dormant());
        self.rebuild();
        self.hits.clear();
        self.painted_wt.clear();
        let m = wb.m;
        let th = wb.theme.clone();
        // The explorer's row geometry (density row height; highlight
        // inset 8 px, radius 6).
        let row_h = m.row_h;
        self.msg.style = view_kit::input_style(&th, &m);
        let pad = m.px(8.0);
        self.wsl = wb.features.on(crate::features::Feature::Remote) && crate::host::ui::local_folder_in_wsl(wb).is_some();
        let (is_repo, notice) = {
            let s = self.s.borrow();
            (s.is_repo, notice(&s, self.wsl))
        };
        if wb.workspace.is_none() {
            let l = cx.text().shape("You have not yet opened a folder.", FontId::UI, m.ui, th.sidebar_fg);
            scene.draw_text_line(&l, Point::new(rect.x + m.px(20.0), rect.y + m.px(8.0)), row_h);
            return;
        }
        // The host is unreachable: no repository state that would look live.
        if let Some(why) = wb.host.offline() {
            let l = cx.text().shape(&why, FontId::UI, m.ui, th.desc_fg);
            scene.draw_text_line(&l, Point::new(rect.x + m.px(20.0), rect.y + m.px(8.0)), row_h);
            return;
        }
        if let Some(n) = notice.as_ref().filter(|n| n.kind != "loading") {
            // Why git could not read the repository (or that it is still reading), with the
            // ways out as buttons (VS Code's welcome-view layout, like Initialize Repository).
            let w = rect.w - pad * 2.0 - m.px(12.0);
            let mut y = rect.y + m.px(10.0);
            for l in wrap(cx, &n.text, w, m.ui) {
                let sl = cx.text().shape(&l, FontId::UI, m.ui, th.desc_fg);
                scene.draw_text_line(&sl, Point::new(rect.x + pad + m.px(8.0), y), row_h);
                y += row_h;
            }
            for (i, a) in n.actions.iter().enumerate() {
                let b = Rect::new(rect.x + pad + m.px(8.0), y + m.px(8.0), rect.w - (pad + m.px(8.0)) * 2.0, m.px(26.0));
                let hov = self.hover == Some(Hit::Notice(*a));
                if i == 0 {
                    view_kit::paint_button(scene, cx, &th, &m, b, a.label(), hov, true);
                } else {
                    view_kit::paint_secondary_button(scene, cx, &th, &m, b, a.label(), hov);
                }
                self.hits.push((b, Hit::Notice(*a)));
                y += m.px(34.0);
            }
            return;
        }
        if is_repo == Some(false) {
            let w = rect.w - pad * 2.0 - m.px(12.0);
            let text = "The folder currently open doesn't have a Git repository. You can initialize a repository which will enable source control features powered by Git.";
            let mut y = rect.y + m.px(10.0);
            for l in wrap(cx, text, w, m.ui) {
                let sl = cx.text().shape(&l, FontId::UI, m.ui, th.desc_fg);
                scene.draw_text_line(&sl, Point::new(rect.x + pad + m.px(8.0), y), row_h);
                y += row_h;
            }
            let b = Rect::new(rect.x + pad + m.px(8.0), y + m.px(8.0), rect.w - (pad + m.px(8.0)) * 2.0, m.px(26.0));
            let hov = self.hover == Some(Hit::Init);
            view_kit::paint_button(scene, cx, &th, &m, b, "Initialize Repository", hov, true);
            self.hits.push((b, Hit::Init));
            return;
        }
        if notice.is_some() {
            let l = cx.text().shape(LOADING, FontId::UI, m.ui, th.desc_fg);
            scene.draw_text_line(&l, Point::new(rect.x + m.px(20.0), rect.y + m.px(8.0)), row_h);
            return;
        }
        // ---- header: branch + refresh
        let (header, rest) = rect.split_top(row_h);
        scene.fill_rect(header, th.section_header_bg);
        let (branch, ahead, behind) = self.branch_label();
        let is = m.px(16.0);
        icons::draw(scene, Icon::Branch, Rect::new(header.x + m.px(6.0), header.y + (header.h - is) * 0.5, is, is), th.section_header_fg);
        let mut label = branch;
        // The counts as the status bar's sync item shows them (VS Code's `syncLabel`).
        let counts = super::sync::sync_label(ahead, behind);
        if !counts.is_empty() {
            label.push(' ');
            label.push_str(&counts);
        }
        let st = TextStyle::color(th.section_header_fg).bold();
        let l = cx.text().shape_line(&label, FontId::UI, m.ui_small, &[(0..label.len(), st)]);
        scene.draw_text_line(&l, Point::new(header.x + m.px(26.0), header.y), header.h);
        let mb = Rect::new(header.right() - m.px(28.0), header.y + (header.h - m.px(22.0)) * 0.5, m.px(22.0), m.px(22.0));
        let rb = Rect::new(mb.x - m.px(24.0), mb.y, m.px(22.0), m.px(22.0));
        let hov = self.hover == Some(Hit::Refresh);
        view_kit::icon_button(scene, &th, rb, hov, |sc, r, c| icons::draw(sc, Icon::Refresh, r, c));
        self.hits.push((rb, Hit::Refresh));
        let hov = self.hover == Some(Hit::More);
        view_kit::icon_button(scene, &th, mb, hov, |sc, r, c| icons::draw(sc, Icon::Ellipsis, r, c));
        self.hits.push((mb, Hit::More));
        // A running sync / pull / push / fetch: VS Code's progress bar under the view's title.
        let (busy, spin) = {
            let s = self.s.borrow();
            (s.net.running.as_ref().is_some_and(|r| !r.silent), s.net.spin)
        };
        if busy {
            let bw = (rest.w * 0.25).max(m.px(20.0));
            let x = rest.x + (rest.w + bw) * (spin as f32 / 12.0) - bw;
            let bar = Rect::new(x.max(rest.x), rest.y, (x + bw).min(rest.right()) - x.max(rest.x), m.px(2.0));
            scene.fill_rect(bar, th.progress);
        }
        // ---- message box + commit button
        let lh = m.px(18.0);
        let box_h = self.msg.height(lh, 3.0).max(m.px(26.0));
        let input_r = Rect::new(rest.x + pad, rest.y + m.px(8.0), rest.w - pad * 2.0, box_h);
        let n_staged = self.groups[Section::Staged.idx()].len();
        let branch_name = self.s.borrow().state.as_ref().and_then(|s| s.branch.name.clone()).unwrap_or_else(|| "HEAD".into());
        self.msg.placeholder = format!("Message (Ctrl+Enter to commit on \"{branch_name}\")");
        self.msg.paint(scene, cx, input_r, lh);
        self.hits.push((input_r, Hit::Input));
        let btn_r = Rect::new(input_r.x, input_r.bottom() + m.px(6.0), input_r.w, m.px(26.0));
        let nothing_to_commit = n_staged == 0 && self.groups[Section::Changes.idx()].is_empty() && self.groups[Section::Merge.idx()].is_empty();
        let action = if nothing_to_commit { super::sync::action_button(wb, &self.s.borrow()) } else { None };
        if let Some((label, icon, _, enabled)) = action {
            let hov = self.hover == Some(Hit::Action);
            let bg = if hov && enabled { th.button_hover_bg } else { th.button_bg };
            scene.fill_rounded(btn_r, m.px(8.0), if enabled { bg } else { bg.fade(0.5) });
            let fg = if enabled { th.button_fg } else { th.button_fg.fade(0.6) };
            let l = cx.text().shape(&label, FontId::UI, m.ui, fg);
            let gw = m.px(14.0);
            let total = gw + m.px(6.0) + l.width();
            let x0 = btn_r.x + (btn_r.w - total) * 0.5;
            icons::draw(scene, icon, Rect::new(x0, btn_r.y + (btn_r.h - gw) * 0.5, gw, gw), fg);
            scene.draw_text_line(&l, Point::new(x0 + gw + m.px(6.0), btn_r.y), btn_r.h);
            self.hits.push((btn_r, Hit::Action));
        } else {
            let hov = self.hover == Some(Hit::Commit);
            let enabled = n_staged > 0 || !self.groups[Section::Changes.idx()].is_empty();
            let bg = if hov && enabled { th.button_hover_bg } else { th.button_bg };
            scene.fill_rounded(btn_r, m.px(8.0), if enabled { bg } else { bg.fade(0.5) });
            let label = "Commit";
            let fg = if enabled { th.button_fg } else { th.button_fg.fade(0.6) };
            let l = cx.text().shape(label, FontId::UI, m.ui, fg);
            let gw = m.px(14.0);
            let total = gw + m.px(6.0) + l.width();
            let x0 = btn_r.x + (btn_r.w - total) * 0.5;
            view_kit::draw_glyph(scene, Glyph::Check, Rect::new(x0, btn_r.y + (btn_r.h - gw) * 0.5, gw, gw), fg);
            scene.draw_text_line(&l, Point::new(x0 + gw + m.px(6.0), btn_r.y), btn_r.h);
            self.hits.push((btn_r, Hit::Commit));
        }
        let body = Rect::new(rest.x, btn_r.bottom() + m.px(8.0), rest.w, (rect.bottom() - btn_r.bottom() - m.px(8.0)).max(0.0));
        self.list_rect = body;
        // ---- list
        let content_h = self.content_h();
        self.scroll = self.scroll.clamp(0.0, (content_h - body.h).max(0.0));
        let range = self.visible(self.scroll, body.h);
        scene.push_clip(body);
        let sel_bg = if focused && !self.msg.is_focused() { th.list_active_bg } else { th.list_inactive_bg };
        let mut texts = Vec::new();
        for vi in range {
            let y = body.y + self.ys[vi] - self.scroll;
            let this_h = self.ys[vi + 1] - self.ys[vi];
            let rr = Rect::new(body.x, y, body.w - m.px(10.0), this_h);
            let hl = Rect::new(body.x + m.px(8.0), y, (body.w - m.px(16.0)).max(0.0), this_h);
            let hovered = matches!(self.hover, Some(Hit::Row(i)) | Some(Hit::RowAction(i, _)) | Some(Hit::WtRowAction(i, _)) if i == vi);
            let selected = self.selected == Some(vi);
            if self.rows[vi] == RowKind::WtFree {
                // A button, not a row: no row highlight, and only the button takes clicks.
                let Some(label) = worktrees::clean_label(&self.s.borrow().wt) else { continue };
                let b = Rect::new(hl.x, y + ((this_h - row_h) * 0.5).floor(), hl.w, row_h);
                let key_focus = selected && focused && !self.msg.is_focused();
                worktrees_view::paint_clean_button(scene, cx, &th, &m, b, &label, self.hover == Some(Hit::WtFree), key_focus);
                self.hits.push((b, Hit::WtFree));
                continue;
            }
            if selected {
                scene.fill_rounded(hl, m.px(6.0), sel_bg);
                if focused && !self.msg.is_focused() {
                    scene.border(hl, 1.0, m.px(6.0), th.list_focus_outline);
                }
            } else if hovered {
                scene.fill_rounded(hl, m.px(6.0), th.list_hover_bg);
            }
            self.hits.push((rr, Hit::Row(vi)));
            let btn = m.px(20.0);
            let by = y + (row_h - btn) * 0.5;
            match self.rows[vi] {
                RowKind::WtHeader => {
                    if th.section_header_bg.a > 0.0 {
                        scene.fill_rect(rr, th.section_header_bg);
                    }
                    let (expanded, text) = {
                        let sh = self.s.borrow();
                        (sh.wt.expanded, worktrees_view::header_text(&sh.wt.rows, &sh.wt.sizes))
                    };
                    let isz = m.px(16.0);
                    let ic = if expanded { Icon::ChevronDown } else { Icon::ChevronRight };
                    icons::draw(scene, ic, Rect::new(rr.x + m.px(2.0), y + (row_h - isz) * 0.5, isz, isz), th.section_header_fg);
                    worktrees_view::paint_header_text(scene, cx, &th, &m, &text, Point::new(rr.x + m.px(20.0), y), row_h);
                    let key_focus = selected && focused && !self.msg.is_focused();
                    if hovered || key_focus || matches!(self.hover, Some(Hit::WtRefresh | Hit::WtMore | Hit::WtClean)) {
                        // Right to left: Refresh, "···" (Prune Stale Entries) and, while the
                        // section is collapsed and a row is Safe, Clean Up Safe Worktrees (the
                        // expanded section has its button under the header).
                        let mut x = rr.right() - m.px(8.0) - btn;
                        let b = Rect::new(x, by, btn, btn);
                        let hv = self.hover == Some(Hit::WtRefresh);
                        view_kit::icon_button(scene, &th, b, hv, |sc, r, _| icons::draw(sc, Icon::Refresh, r, th.icon_subtle));
                        self.hits.push((b, Hit::WtRefresh));
                        x -= btn + m.px(2.0);
                        let b = Rect::new(x, by, btn, btn);
                        let hv = self.hover == Some(Hit::WtMore);
                        view_kit::icon_button(scene, &th, b, hv, |sc, r, _| icons::draw(sc, Icon::Ellipsis, r, th.icon_subtle));
                        self.hits.push((b, Hit::WtMore));
                        if !expanded && self.s.borrow().wt.rows.iter().any(worktrees_view::is_clean_candidate) {
                            x -= btn + m.px(2.0);
                            let b = Rect::new(x, by, btn, btn);
                            let hv = self.hover == Some(Hit::WtClean);
                            view_kit::icon_button(scene, &th, b, hv, |sc, r, _| view_kit::draw_glyph(sc, Glyph::ClearAll, r, th.icon_subtle));
                            self.hits.push((b, Hit::WtClean));
                        }
                    }
                }
                RowKind::WtFree => {} // painted above
                RowKind::WtNote => {
                    let text = worktrees::note_text(&self.s.borrow().wt).unwrap_or_default();
                    let l = cx.text().shape(&text, FontId::UI, m.ui_small, th.desc_fg);
                    texts.push((rr, l, Point::new(rr.x + m.px(30.0), y)));
                }
                RowKind::Wt(i) => {
                    // Inline actions on the second line, at the right, while hovered or selected.
                    let acts = if hovered || selected { wt_row_actions(&self.s, i).map(|(_, a)| a).unwrap_or_default() } else { Vec::new() };
                    let mut right = rr.right() - m.px(8.0);
                    let by2 = y + row_h + (row_h - btn) * 0.5;
                    for act in acts.iter().rev() {
                        let b = Rect::new(right - btn, by2, btn, btn);
                        let hv = self.hover == Some(Hit::WtRowAction(vi, *act));
                        view_kit::icon_button(scene, &th, b, hv, |sc, r, c| wt_act_glyph(sc, *act, r, c));
                        self.hits.push((b, Hit::WtRowAction(vi, *act)));
                        right -= btn + m.px(2.0);
                    }
                    let reserve = rr.right() - m.px(8.0) - right;
                    let (row, t) = {
                        let mut sh = self.s.borrow_mut();
                        let Some(row) = sh.wt.rows.get(i).cloned() else { continue };
                        self.painted_wt.push((vi, row.path.clone()));
                        let busy = sh.wt.busy.is_some();
                        sh.wt.texts_built += 1;
                        let t = worktrees_view::row_texts(&row, sh.wt.sizes.get(&row.path).map(|(_, s)| s), busy, worktrees_view::now_ms());
                        (row, t)
                    };
                    let fg = if selected && focused && !self.msg.is_focused() { th.list_active_fg } else { th.fg };
                    worktrees_view::paint_row(scene, cx, &th, &m, &row, &t, rr, fg, reserve);
                }
                RowKind::Header(sec) => {
                    if th.section_header_bg.a > 0.0 {
                        scene.fill_rect(rr, th.section_header_bg);
                    }
                    let isz = m.px(16.0);
                    let ic = if self.collapsed[sec.idx()] { Icon::ChevronRight } else { Icon::ChevronDown };
                    icons::draw(scene, ic, Rect::new(rr.x + m.px(2.0), y + (row_h - isz) * 0.5, isz, isz), th.section_header_fg);
                    // Section headers: `ui.small` semibold, sentence case.
                    let title = sec.title().to_string();
                    let st = TextStyle::color(th.section_header_fg);
                    let l = cx.text().shape_line(&title, FontId::UI_SEMIBOLD, m.ui_small, &[(0..title.len(), st)]);
                    scene.draw_text_line(&l, Point::new(rr.x + m.px(20.0), y), row_h);
                    let count = self.groups[sec.idx()].len();
                    let bw = view_kit::paint_badge(scene, cx, &th, &m, rr.right() - m.px(8.0), y + row_h * 0.5, count);
                    if hovered || selected {
                        let mut x = rr.right() - m.px(8.0) - bw - m.px(4.0);
                        let acts: &[Act] = match sec {
                            Section::Staged => &[Act::UnstageAll],
                            _ => &[Act::StageAll, Act::DiscardAll],
                        };
                        for act in acts {
                            let b = Rect::new(x - btn, by, btn, btn);
                            let hv = self.hover == Some(Hit::RowAction(vi, *act));
                            view_kit::icon_button(scene, &th, b, hv, |sc, r, c| act_glyph(sc, *act, r, c));
                            self.hits.push((b, Hit::RowAction(vi, *act)));
                            x -= btn + m.px(2.0);
                        }
                    }
                }
                RowKind::File(sec, i) => {
                    let Some(e) = self.groups[sec.idx()].get(i).cloned() else { continue };
                    let colors = self.s.borrow().colors;
                    let col = colors.of_kind(e.kind);
                    let letter_w = m.px(22.0);
                    let mut right = rr.right() - letter_w;
                    let show_actions = hovered || selected;
                    let acts: &[Act] = match sec {
                        Section::Staged => &[Act::Open, Act::Unstage],
                        _ => &[Act::Open, Act::Discard, Act::Stage],
                    };
                    let mut action_left = rr.right() - letter_w;
                    if show_actions {
                        for act in acts.iter().rev() {
                            let b = Rect::new(right - btn, by, btn, btn);
                            let hv = self.hover == Some(Hit::RowAction(vi, *act));
                            view_kit::icon_button(scene, &th, b, hv, |sc, r, c| act_glyph(sc, *act, r, c));
                            self.hits.push((b, Hit::RowAction(vi, *act)));
                            right -= btn + m.px(2.0);
                        }
                        action_left = right;
                    }
                    let x = rr.x + m.px(24.0);
                    let deleted = e.kind == GitStatusKind::Deleted;
                    let fg = if selected && focused && !self.msg.is_focused() { th.list_active_fg } else { col };
                    let mut st = TextStyle::color(fg);
                    st.strikethrough = deleted;
                    let l = cx.text().shape_line(&e.name, FontId::UI, m.ui, &[(0..e.name.len(), st)]);
                    let nw = l.width();
                    let clip = Rect::new(x, y, (action_left - x - m.px(4.0)).max(0.0), row_h);
                    texts.push((clip, l, Point::new(x, y)));
                    if !e.dir.is_empty() {
                        let d = cx.text().shape(&e.dir, FontId::UI, m.ui_small, th.desc_fg);
                        texts.push((clip, d, Point::new(x + nw + m.px(6.0), y)));
                    }
                    let lt = letter(e.kind);
                    let ll = cx.text().shape(lt, FontId::UI, m.ui_small, col);
                    texts.push((rr, ll.clone(), Point::new(rr.right() - letter_w * 0.5 - ll.width() * 0.5 - m.px(2.0), y)));
                    // status dot-less letter colouring of the name via a thin left marker
                    let _ = col;
                }
            }
        }
        if self.lead > 0.0 {
            let l = cx.text().shape("No changes.", FontId::UI, m.ui, th.desc_fg);
            texts.push((body, l, Point::new(body.x + m.px(20.0), body.y - self.scroll)));
        }
        for (clip, l, p) in texts {
            scene.push_clip(clip);
            scene.draw_text_line(&l, p, row_h);
            scene.pop_clip();
        }
        scene.pop_clip();
        let track = Rect::new(body.right() - m.px(10.0), body.y, m.px(10.0), body.h);
        let sm = ScrollMetrics { viewport: body.h, content: content_h, offset: self.scroll };
        let style = crate::editor::paint_style(&th);
        self.scrollbar.paint(scene, track, sm, &style);
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        // Keys / text for the message box.
        if self.msg.is_focused() {
            match ev {
                Event::KeyDown { key: Key::Escape, .. } => {
                    self.set_input_focus(false);
                    cx.request_redraw();
                    return true;
                }
                Event::KeyDown { key: Key::Tab, mods, .. } if !mods.shift => {
                    self.set_input_focus(false);
                    if self.selected.is_none() && !self.rows.is_empty() {
                        self.selected = Some(0);
                    }
                    cx.request_redraw();
                    return true;
                }
                Event::KeyDown { .. } | Event::TextInput(_) | Event::ImePreedit { .. } => {
                    let r = self.msg.event(ev, cx);
                    if r.submitted {
                        self.try_commit(wb, cx);
                    }
                    return r.handled || r.changed;
                }
                _ => {}
            }
        }
        match ev {
            Event::KeyDown { key, mods, .. } if self.list_focus || !self.msg.is_focused() => {
                self.list_focus = true;
                match key {
                    Key::Down => self.move_selection(1),
                    Key::Up => {
                        if self.selected == Some(0) || self.selected.is_none() {
                            self.set_input_focus(true);
                        } else {
                            self.move_selection(-1);
                        }
                    }
                    Key::Home => self.selected = (!self.rows.is_empty()).then_some(0),
                    Key::End => self.selected = self.rows.len().checked_sub(1),
                    Key::Enter => self.activate(wb, cx),
                    Key::Left | Key::Right => {
                        if let Some(row) = self.selected {
                            match self.rows.get(row).copied() {
                                Some(RowKind::Header(s)) => {
                                    self.collapsed[s.idx()] = matches!(key, Key::Left);
                                    self.rebuild();
                                }
                                Some(RowKind::WtHeader) => self.set_wt_expanded(wb, !matches!(key, Key::Left)),
                                _ => {}
                            }
                        }
                    }
                    Key::Char('c') if mods.cmd() => return false,
                    Key::Tab => self.set_input_focus(true),
                    _ => return false,
                }
                cx.request_redraw();
                true
            }
            Event::MouseMove { pos, .. } => {
                if let Some(off) = self.scrollbar_move(wb, *pos) {
                    self.scroll = off;
                    cx.request_redraw();
                    return true;
                }
                let h = self.hits.iter().rev().find(|(r, _)| r.contains(*pos)).map(|(_, h)| *h);
                // Inside the list rect only list hits count.
                let h = match h {
                    Some(h) if in_list(&h) && !self.list_rect.contains(*pos) => None,
                    other => other,
                };
                if h != self.hover {
                    self.hover = h;
                    cx.request_redraw();
                }
                false
            }
            Event::MouseLeave => {
                self.hover = None;
                cx.request_redraw();
                false
            }
            Event::MouseUp { .. } => {
                if self.scrollbar.mouse_up() {
                    cx.request_redraw();
                    return true;
                }
                false
            }
            Event::Scroll { delta, pos, .. } if rect.contains(*pos) => {
                let max = (self.content_h() - self.list_rect.h).max(0.0);
                self.scroll = (self.scroll + delta.y).clamp(0.0, max);
                cx.request_redraw();
                true
            }
            Event::MouseDown { button, pos, .. } => {
                let m = wb.m;
                let track = Rect::new(self.list_rect.right() - m.px(10.0), self.list_rect.y, m.px(10.0), self.list_rect.h);
                let sm = ScrollMetrics { viewport: self.list_rect.h, content: self.content_h(), offset: self.scroll };
                let style = crate::editor::paint_style(&wb.theme);
                if let Some(off) = self.scrollbar.mouse_down(*pos, track, sm, &style) {
                    self.scroll = off;
                    cx.request_redraw();
                    return true;
                }
                let hit = self
                    .hits
                    .iter()
                    .rev()
                    .find(|(r, h)| r.contains(*pos) && (!in_list(h) || self.list_rect.contains(*pos)))
                    .map(|(_, h)| *h);
                if !matches!(hit, Some(Hit::Input)) {
                    self.msg.set_focused(false);
                }
                if *button == MouseButton::Right
                    && let Some(Hit::Row(vi) | Hit::WtRowAction(vi, _)) = hit
                    && let Some((path, acts)) = self.resolve(vi)
                {
                    self.list_focus = true;
                    self.selected = Some(vi);
                    wb.open_context_menu(*pos, wt_menu(&path, &acts));
                    cx.request_redraw();
                    return true;
                }
                if *button != MouseButton::Left {
                    return hit.is_some();
                }
                match hit {
                    Some(Hit::Input) => {
                        let _ = self.msg.event(ev, cx);
                        self.list_focus = false;
                    }
                    Some(Hit::Refresh) => {
                        if let Some(ws) = wb.workspace.as_ref() {
                            ws.git.refresh();
                        }
                    }
                    Some(Hit::WtRefresh) => worktrees::scan_now(wb, &self.s),
                    Some(Hit::WtClean | Hit::WtFree) => {
                        wb.run_command(cx, "git.worktrees.cleanSafe", &Value::Null);
                    }
                    Some(Hit::WtMore) => {
                        let r = self.hits.iter().find(|(_, h)| *h == Hit::WtMore).map(|(r, _)| *r).unwrap_or(Rect::ZERO);
                        wb.open_context_menu(Point::new(r.x, r.bottom()), vec![crate::menu::MenuEntry::item("Prune Stale Entries", "git.worktrees.prune")]);
                    }
                    Some(Hit::WtRowAction(vi, act)) => {
                        self.list_focus = true;
                        // Only the painted worktree, and only if it still offers this action.
                        if let Some((path, acts)) = self.resolve(vi)
                            && acts.contains(&act)
                        {
                            wb.run_command(cx, act.command(), &json!({ "path": path }));
                        }
                    }
                    Some(Hit::Commit) => self.try_commit(wb, cx),
                    Some(Hit::More) => {
                        let r = self.hits.iter().find(|(_, h)| *h == Hit::More).map(|(r, _)| *r).unwrap_or(Rect::ZERO);
                        let at = Point::new(r.x, r.bottom());
                        wb.open_context_menu(at, super::sync::more_actions_entries(at));
                    }
                    Some(Hit::Action) => {
                        let action = super::sync::action_button(wb, &self.s.borrow());
                        if let Some((_, _, command, true)) = action {
                            wb.run_command(cx, command, &Value::Null);
                        }
                    }
                    Some(Hit::Init) => {
                        let s = self.s.clone();
                        run_op(wb, &s, Op::Init);
                    }
                    Some(Hit::Notice(a)) => match a {
                        NoticeAct::ReopenWsl => {
                            wb.run_command(cx, "remote-wsl.reopenInWSL", &Value::Null);
                        }
                        NoticeAct::Trust => confirm_trust(wb, &self.s),
                        NoticeAct::Retry => {
                            if let Some(ws) = wb.workspace.as_ref() {
                                ws.git.refresh();
                            }
                        }
                        NoticeAct::Cancel => {
                            if let Some(ws) = wb.workspace.as_ref() {
                                ws.git.cancel_load();
                            }
                        }
                    },
                    Some(Hit::RowAction(row, act)) => {
                        self.do_act(wb, cx, row, act);
                        self.list_focus = true;
                    }
                    Some(Hit::Row(row)) => {
                        self.list_focus = true;
                        self.selected = Some(row);
                        match self.rows.get(row).copied() {
                            Some(RowKind::Header(s)) => {
                                self.collapsed[s.idx()] = !self.collapsed[s.idx()];
                                self.rebuild();
                            }
                            Some(RowKind::File(..)) => self.open_diff_row(wb, row),
                            Some(RowKind::WtHeader) => {
                                let on = !self.s.borrow().wt.expanded;
                                self.set_wt_expanded(wb, on);
                            }
                            Some(RowKind::Wt(_) | RowKind::WtNote | RowKind::WtFree) | None => {}
                        }
                    }
                    None => {
                        self.list_focus = true;
                        return false;
                    }
                }
                cx.request_redraw();
                true
            }
            _ => false,
        }
    }
}

impl ScmView {
    fn resolve(&self, vi: usize) -> Option<(String, Vec<WtAct>)> {
        let sh = self.s.borrow();
        resolve_wt(&self.painted_wt, vi, &sh.wt.rows, &sh.wt.sizes)
    }

    fn scrollbar_move(&mut self, wb: &Workbench, pos: Point) -> Option<f32> {
        let m = wb.m;
        let track = Rect::new(self.list_rect.right() - m.px(10.0), self.list_rect.y, m.px(10.0), self.list_rect.h);
        let sm = ScrollMetrics { viewport: self.list_rect.h, content: self.content_h(), offset: self.scroll };
        let style = crate::editor::paint_style(&wb.theme);
        self.scrollbar.mouse_move(pos, track, sm, &style)
    }
}

fn wt_act_glyph(sc: &mut Scene, act: WtAct, r: Rect, c: ferrum_gfx::Color) {
    match act {
        WtAct::DeleteCache => view_kit::draw_glyph(sc, Glyph::ClearAll, r, c),
        WtAct::Delete => icons::draw(sc, Icon::Close, r, c),
        WtAct::Unlock => icons::draw(sc, Icon::Lock, r, c),
    }
}

fn act_glyph(sc: &mut Scene, act: Act, r: ferrum_gfx::Rect, c: ferrum_gfx::Color) {
    match act {
        Act::Open => view_kit::draw_glyph(sc, Glyph::OpenFile, r, c),
        Act::Stage | Act::StageAll => view_kit::draw_glyph(sc, Glyph::Plus, r, c),
        Act::Unstage | Act::UnstageAll => view_kit::draw_glyph(sc, Glyph::Minus, r, c),
        Act::Discard | Act::DiscardAll => view_kit::draw_glyph(sc, Glyph::Discard, r, c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_workspace::git::worktrees::{Badge, Creator, Row};
    use std::path::PathBuf;

    fn row(p: &str, badge: Badge) -> Row {
        Row {
            path: PathBuf::from(p),
            name: p.trim_start_matches('/').into(),
            head: None,
            branch: None,
            main: false,
            protected: false,
            contains_worktree: false,
            creator: Creator::ClaudeCode,
            badge,
            lock: None,
            holders: Vec::new(),
            bases: Vec::new(),
            lost: Vec::new(),
            changes: Vec::new(),
            changes_more: 0,
            ignored_other: Vec::new(),
            ignored_other_count: 0,
            stamp_ms: None,
            last_activity_ms: None,
            note: None,
            git_dir: None,
        }
    }

    #[test]
    fn a_click_acts_on_the_row_that_was_painted_not_on_its_old_index() {
        let painted = vec![(3usize, PathBuf::from("/w/a"))];
        // Painted: list row 3 showed "/w/a" (Has work). Then a scan replaced the rows: index 0
        // is now "/w/b", and "/w/a" moved to index 1.
        let rows = vec![row("/w/b", Badge::HasWork), row("/w/a", Badge::HasWork)];
        let (path, acts) = resolve_wt(&painted, 3, &rows, &Default::default()).unwrap();
        assert_eq!(path, "/w/a");
        assert_eq!(acts, vec![WtAct::Delete]);
        // The painted row is gone: nothing to act on.
        let rows = vec![row("/w/b", Badge::HasWork)];
        assert_eq!(resolve_wt(&painted, 3, &rows, &Default::default()), None);
        // It is still there but no longer offers Delete… (Safe now): the action is not offered.
        let rows = vec![row("/w/a", Badge::Safe)];
        assert_eq!(resolve_wt(&painted, 3, &rows, &Default::default()).unwrap().1, Vec::<WtAct>::new());
        // A list row that was not a painted worktree row.
        assert_eq!(resolve_wt(&painted, 4, &rows, &Default::default()), None);
    }

    #[test]
    fn trust_writes_only_a_local_refusal() {
        use ferrum_workspace::git::RepoProblem::{Failed, Unsafe};
        let u = Unsafe { path: "/srv/r".into() };
        assert_eq!(trust_path(Some(&u), false), Some("/srv/r".into()));
        assert_eq!(trust_path(Some(&u), true), None, "a remote refusal is never written to the local config");
        assert_eq!(trust_path(Some(&Failed { message: "x".into() }), false), None);
        assert_eq!(trust_path(None, false), None);
    }

    #[test]
    fn the_remote_command_quotes_odd_paths() {
        let cmd = |p: &str| unsafe_remote(p).split("safe.directory ").nth(1).unwrap().split(" (on that host)").next().unwrap().to_string();
        assert_eq!(cmd("/srv/r"), "/srv/r");
        assert_eq!(cmd("/srv/my repo"), "'/srv/my repo'");
        assert_eq!(cmd("/srv/it's"), r#"'/srv/it'\''s'"#);
        assert_eq!(cmd("/srv/say \"hi\""), "'/srv/say \"hi\"'");
        assert_eq!(cmd("/srv/a$b"), "'/srv/a$b'");
        assert_eq!(cmd("/srv/a`b`"), "'/srv/a`b`'");
        assert_eq!(cmd("/srv/a\nb"), "'/srv/a\nb'", "a newline in single quotes is literal (the client already refuses such a path)");
        assert_eq!(cmd("~x"), "'~x'");
        assert_eq!(cmd("/srv/a*b"), "'/srv/a*b'");
        assert_eq!(cmd("-x"), "-x", "plain; the client only accepts absolute paths, so a leading dash never reaches here");
        assert_eq!(cmd(""), "''");
    }
}

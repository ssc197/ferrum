//! Small persisted UI state (recent folders, per-workspace tabs, window size).

use crate::settings::config_dir;
use crate::util::write_atomic;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const MAX_RECENT: usize = 20;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabState {
    pub path: PathBuf,
    /// 0-based cursor position (byte column).
    pub line: u32,
    pub column: u32,
    pub scroll_top: f32,
    pub pinned: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceState {
    pub open_tabs: Vec<TabState>,
    pub active_tab: Option<usize>,
    pub expanded_dirs: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowState {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

impl Default for WindowState {
    fn default() -> Self {
        WindowState { x: None, y: None, width: 1280, height: 800, maximized: false }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppState {
    /// Most recent first.
    pub recent_folders: Vec<PathBuf>,
    /// Keyed by workspace folder path.
    pub workspaces: BTreeMap<String, WorkspaceState>,
    pub window: Option<WindowState>,
    /// Folder the last file / folder dialog ended in (start folder of the next one).
    pub last_dialog_dir: Option<PathBuf>,
    /// Remote folders, most recent first, as `wsl+<distro>:<linux path>` keys.
    pub recent_remote_folders: Vec<String>,
    /// Notifications the user asked not to see again (by key).
    pub dont_show: Vec<String>,
    /// Answer to "this folder is in WSL: reopen it there?" (`always` / `never`; absent: ask).
    pub wsl_unc_choice: Option<String>,
    /// Folders (`wsl+<distro>:<linux path>` keys) for which the user chose "Don't Ask Again
    /// for This Folder".
    pub wsl_unc_never_folders: Vec<String>,
    /// Collapsed folds per file (keyed by its path; applied only to the same text).
    pub folds: BTreeMap<String, FoldMemo>,
}

/// Files whose folds are remembered (least recently saved forgotten first).
pub const MAX_FOLD_FILES: usize = 200;

/// The collapsed folds of one file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FoldMemo {
    /// Identity of the text they were made for (`<length>:<hash>`).
    pub text: String,
    /// (header line, last hidden line), 0-based.
    pub folds: Vec<(u32, u32)>,
    /// Recency counter.
    pub used: u64,
}

impl AppState {
    pub fn add_recent_folder(&mut self, p: &Path) {
        self.recent_folders.retain(|x| x != p);
        self.recent_folders.insert(0, p.to_path_buf());
        self.recent_folders.truncate(MAX_RECENT);
    }

    /// Remember a remote folder (`wsl+<distro>:<path>`), most recent first.
    pub fn add_recent_remote_folder(&mut self, key: &str) {
        self.recent_remote_folders.retain(|x| x != key);
        self.recent_remote_folders.insert(0, key.to_string());
        self.recent_remote_folders.truncate(MAX_RECENT);
    }

    pub fn workspace(&self, root: &Path) -> Option<&WorkspaceState> {
        self.workspaces.get(root.to_string_lossy().as_ref())
    }

    pub fn workspace_mut(&mut self, root: &Path) -> &mut WorkspaceState {
        self.workspaces.entry(root.to_string_lossy().into_owned()).or_default()
    }

    /// The session of a remote folder, keyed by its remote key (`wsl+<distro>:<path>`; such a
    /// key never equals a local path). Its tab / folder paths are remote keys too.
    pub fn remote_workspace(&self, key: &str) -> Option<&WorkspaceState> {
        self.workspaces.get(key)
    }

    pub fn remote_workspace_mut(&mut self, key: &str) -> &mut WorkspaceState {
        self.workspaces.entry(key.to_string()).or_default()
    }

    /// Remember (or with `None` forget) the folds of the file `key`.
    pub fn set_folds(&mut self, key: &str, memo: Option<FoldMemo>) {
        let Some(mut m) = memo else {
            self.folds.remove(key);
            return;
        };
        if self.folds.get(key).is_some_and(|old| old.text == m.text && old.folds == m.folds) {
            return;
        }
        m.used = self.folds.values().map(|f| f.used).max().unwrap_or(0) + 1;
        self.folds.insert(key.to_string(), m);
        while self.folds.len() > MAX_FOLD_FILES {
            let Some(oldest) = self.folds.iter().min_by_key(|(_, f)| f.used).map(|(k, _)| k.clone()) else { break };
            self.folds.remove(&oldest);
        }
    }
}

pub struct StateStore {
    path: PathBuf,
    pub state: AppState,
}

impl StateStore {
    /// Load `path`; a missing or corrupt file yields default state.
    pub fn load(path: PathBuf) -> StateStore {
        let state = match crate::safe_read::read_to_string(&path, &crate::safe_read::ReadPolicy::config().with_max(64 * 1024 * 1024)) {
            Ok(t) => serde_json::from_str(&t).unwrap_or_else(|e| {
                log::warn!("ignoring corrupt state file {}: {e}", path.display());
                AppState::default()
            }),
            Err(crate::safe_read::ReadError::NotFound) => AppState::default(),
            Err(e) => {
                log::warn!("ignoring state file {}: {e}", path.display());
                AppState::default()
            }
        };
        StateStore { path, state }
    }

    /// `~/.config/ferrum/state.json`.
    pub fn load_default() -> StateStore {
        Self::load(config_dir().join("state.json"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let text = serde_json::to_string_pretty(&self.state)?;
        write_atomic(&self.path, text.as_bytes())?;
        Ok(())
    }

    /// Snapshot and write on a background thread (use from the UI thread).
    pub fn save_in_background(&self) {
        let (path, state) = (self.path.clone(), self.state.clone());
        std::thread::spawn(move || {
            let r = serde_json::to_string_pretty(&state)
                .map_err(anyhow::Error::from)
                .and_then(|t| write_atomic(&path, t.as_bytes()).map_err(Into::into));
            if let Err(e) = r {
                log::warn!("saving state failed: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_are_capped_and_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("state.json");
        let mut s = StateStore::load(p.clone());
        for i in 0..MAX_FOLD_FILES + 5 {
            s.state.set_folds(&format!("/f{i}"), Some(FoldMemo { text: "3:ab".into(), folds: vec![(1, 4)], used: 0 }));
        }
        assert_eq!(s.state.folds.len(), MAX_FOLD_FILES);
        assert!(!s.state.folds.contains_key("/f0"), "the least recent go first");
        s.state.set_folds("/f10", None);
        assert!(!s.state.folds.contains_key("/f10"));
        s.save().unwrap();
        let again = StateStore::load(p);
        assert_eq!(again.state.folds.get("/f20").map(|m| m.folds.clone()), Some(vec![(1, 4)]));
    }

    #[test]
    fn roundtrip_recent_and_corrupt() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("sub/state.json");
        let mut s = StateStore::load(p.clone());
        assert_eq!(s.state, AppState::default());
        for i in 0..25 {
            s.state.add_recent_folder(Path::new(&format!("/f{i}")));
        }
        s.state.add_recent_folder(Path::new("/f10"));
        assert_eq!(s.state.recent_folders.len(), MAX_RECENT);
        assert_eq!(s.state.recent_folders[0], Path::new("/f10"));
        let ws = s.state.workspace_mut(Path::new("/proj"));
        ws.open_tabs.push(TabState { path: "/proj/a.rs".into(), line: 3, column: 7, ..Default::default() });
        ws.active_tab = Some(0);
        s.state.window = Some(WindowState { width: 900, ..Default::default() });
        s.save().unwrap();
        let s2 = StateStore::load(p.clone());
        assert_eq!(s2.state, s.state);
        assert_eq!(s2.state.workspace(Path::new("/proj")).unwrap().open_tabs[0].column, 7);
        // Remote folders are kept apart from local ones (an older file without the field loads).
        let mut s3 = StateStore::load(p.clone());
        s3.state.add_recent_remote_folder("wsl+Ubuntu:/home/me/a");
        s3.state.add_recent_remote_folder("wsl+Ubuntu:/home/me/b");
        s3.state.add_recent_remote_folder("wsl+Ubuntu:/home/me/a");
        s3.save().unwrap();
        let want = vec!["wsl+Ubuntu:/home/me/a".to_string(), "wsl+Ubuntu:/home/me/b".to_string()];
        assert_eq!(StateStore::load(p.clone()).state.recent_remote_folders, want);
        std::fs::write(&p, r#"{"recent_folders": ["/x"]}"#).unwrap();
        assert!(StateStore::load(p.clone()).state.recent_remote_folders.is_empty());
        std::fs::write(&p, "garbage").unwrap();
        assert_eq!(StateStore::load(p).state, AppState::default());
    }
}

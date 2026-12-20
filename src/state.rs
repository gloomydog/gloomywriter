//! Persistent app state (recent files, last document, window geometry) and crash recovery.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::textio::{atomic_write, atomic_write_private};

const MAX_RECENT: usize = 12;

fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Folder name under the platform config / data directories.
const APP_DIR: &str = "gloomywriter";
/// The project's former name; its folders are moved over once (see `migrate_old_dirs`).
const OLD_APP_DIR: &str = "mdlive";

fn config_base() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = home().map(|h| h.join("Library/Application Support"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home().map(|h| h.join(".config")));
    base
}

/// ~/.config/gloomywriter (Linux), %APPDATA%\gloomywriter (Windows),
/// ~/Library/Application Support/gloomywriter (macOS)
fn config_dir() -> Option<PathBuf> {
    config_base().map(|b| b.join(APP_DIR))
}

fn data_base() -> Option<PathBuf> {
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home().map(|h| h.join(".local/share")))
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        config_base()
    }
}

/// ~/.local/share/gloomywriter (Linux); same as config_dir elsewhere.
fn data_dir() -> Option<PathBuf> {
    data_base().map(|b| b.join(APP_DIR))
}

/// Settings, recent files and recovery snapshots from before the rename are moved to the
/// new folders, once (only if the new folder doesn't exist yet).
pub fn migrate_old_dirs() {
    for base in [config_base(), data_base()].into_iter().flatten() {
        let (old, new) = (base.join(OLD_APP_DIR), base.join(APP_DIR));
        if old.is_dir() && !new.exists() {
            let _ = fs::rename(&old, &new);
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct WindowGeom {
    pub width: f64,
    pub height: f64,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub maximized: bool,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(default)]
pub struct AppState {
    pub recent: Vec<PathBuf>,
    pub last: Option<PathBuf>,
    pub restore_last: bool,
    pub window: Option<WindowGeom>,
}

impl Default for AppState {
    fn default() -> Self {
        Self { recent: Vec::new(), last: None, restore_last: true, window: None }
    }
}

impl AppState {
    fn file() -> Option<PathBuf> {
        config_dir().map(|d| d.join("state.json"))
    }

    pub fn load() -> Self {
        Self::file()
            .and_then(|f| fs::read(f).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(f) = Self::file() else { return };
        if let Some(d) = f.parent() {
            let _ = fs::create_dir_all(d);
        }
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            let _ = atomic_write(&f, &json);
        }
    }

    /// Returns false when nothing changed (`p` was already first and the last file).
    pub fn add_recent(&mut self, p: &Path) -> bool {
        if self.recent.first().map(PathBuf::as_path) == Some(p) && self.last.as_deref() == Some(p) {
            return false;
        }
        self.recent.retain(|r| r != p);
        self.recent.insert(0, p.to_path_buf());
        self.recent.truncate(MAX_RECENT);
        self.last = Some(p.to_path_buf());
        true
    }
}

// ---------------------------------------------------------------- crash recovery

/// Snapshot of unsaved work, written periodically while the document is dirty and removed
/// after a save or an explicit discard. Left-over snapshots are offered on the next start.
#[derive(Serialize, Deserialize, Debug)]
pub struct Recovery {
    pub pid: u32,
    pub time: u64,
    pub path: Option<PathBuf>,
    pub mode: String,
    pub text: String,
}

fn recovery_dir() -> Option<PathBuf> {
    data_dir().map(|d| d.join("recovery"))
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// One snapshot per running instance.
fn own_recovery_file() -> Option<PathBuf> {
    recovery_dir().map(|d| d.join(format!("{}.json", std::process::id())))
}

pub fn write_recovery(path: Option<&Path>, mode: &str, text: &str) {
    let Some(f) = own_recovery_file() else { return };
    if let Some(d) = f.parent() {
        let _ = fs::create_dir_all(d);
    }
    // Same JSON as `Recovery`, but borrowing the (possibly large) text instead of copying it.
    #[derive(Serialize)]
    struct RecoveryRef<'a> {
        pid: u32,
        time: u64,
        path: Option<&'a Path>,
        mode: &'a str,
        text: &'a str,
    }
    let r = RecoveryRef { pid: std::process::id(), time: now_secs(), path, mode, text };
    if let Ok(json) = serde_json::to_vec(&r) {
        let _ = atomic_write_private(&f, &json);
    }
}

pub fn clear_recovery() {
    if let Some(f) = own_recovery_file() {
        let _ = fs::remove_file(f);
    }
}

fn process_alive(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        false
    }
}

/// Snapshots left by instances that are no longer running, newest first.
pub fn orphaned_recoveries() -> Vec<(PathBuf, Recovery)> {
    let Some(dir) = recovery_dir() else { return Vec::new() };
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<(PathBuf, Recovery)> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .filter_map(|p| {
            let r: Recovery = serde_json::from_slice(&fs::read(&p).ok()?).ok()?;
            (r.pid != std::process::id() && !process_alive(r.pid)).then_some((p, r))
        })
        .collect();
    v.sort_by_key(|e| std::cmp::Reverse(e.1.time));
    v
}

pub fn age_label(time: u64) -> String {
    let d = now_secs().saturating_sub(time);
    match d {
        0..=89 => "a minute ago".into(),
        90..=3599 => format!("{} minutes ago", d / 60),
        3600..=86399 => format!("{} hours ago", d / 3600),
        _ => format!("{} days ago", d / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_list_dedups_and_caps() {
        let mut s = AppState::default();
        for i in 0..20 {
            s.add_recent(Path::new(&format!("/f{i}.md")));
        }
        assert!(s.add_recent(Path::new("/f5.md")));
        assert!(!s.add_recent(Path::new("/f5.md")), "re-adding the first entry is a no-op");
        assert_eq!(s.recent.len(), MAX_RECENT);
        assert_eq!(s.recent[0], PathBuf::from("/f5.md"));
        assert_eq!(s.recent.iter().filter(|p| p.as_path() == Path::new("/f5.md")).count(), 1);
        assert_eq!(s.last, Some(PathBuf::from("/f5.md")));
    }

    #[test]
    fn state_json_is_forward_compatible() {
        let s: AppState = serde_json::from_str(r#"{"recent":["/a.md"],"unknown":1}"#).unwrap();
        assert_eq!(s.recent, vec![PathBuf::from("/a.md")]);
        assert!(s.restore_last);
    }
}

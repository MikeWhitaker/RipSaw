//! Shared best-effort persistence helpers.
//!
//! Small per-user state files (suggestion history, appearance selection) are
//! written next to the executable when that folder is writable, with
//! `%LOCALAPPDATA%\RipSaw\` as the fallback. All writes are atomic and
//! all I/O errors are deliberately ignored so a read-only install or a
//! missing profile folder never breaks the app.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Folder used under `%LOCALAPPDATA%` for per-user state.
pub const APP_DIR_NAME: &str = "RipSaw";
/// Folder used by versions before the RipSaw rename. Read-only fallback.
pub const LEGACY_APP_DIR_NAME: &str = "UltimateSearch";

/// Resolve where a state file should live.
///
/// The directory containing the executable is preferred when a probe file can
/// be created there. Otherwise `%LOCALAPPDATA%\RipSaw` is used. Both
/// paths are injected so tests never touch the real environment.
pub fn resolve_state_path(
    file_name: &str,
    exe_dir: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Option<PathBuf> {
    resolve_state_path_in(APP_DIR_NAME, file_name, exe_dir, local_app_data)
}

/// Resolve the pre-rename location of a state file, so existing history,
/// appearance, and theme files can be read when no RipSaw file exists yet.
pub fn resolve_legacy_state_path(
    file_name: &str,
    exe_dir: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Option<PathBuf> {
    resolve_state_path_in(LEGACY_APP_DIR_NAME, file_name, exe_dir, local_app_data)
}

fn resolve_state_path_in(
    app_dir_name: &str,
    file_name: &str,
    exe_dir: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = exe_dir {
        if directory_is_writable(dir) {
            return Some(dir.join(file_name));
        }
    }
    local_app_data.map(|base| base.join(app_dir_name).join(file_name))
}

/// Resolve the production state path and make sure the fallback directory
/// exists. Any error leaves persistence disabled or best-effort.
pub fn default_state_path(file_name: &str) -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let path = resolve_state_path(file_name, exe_dir.as_deref(), local_app_data.as_deref())?;
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    Some(path)
}

/// Probe whether a directory accepts a new file.
pub fn directory_is_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    static PROBE_COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = PROBE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let probe = dir.join(format!(
        ".RipSaw.state.probe.{}.{}.{}",
        std::process::id(),
        counter,
        stamp
    ));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Write a UTF-8 file through a sibling temporary file, ignoring all I/O
/// errors. A failed rename leaves the previous file untouched.
pub fn write_atomic(path: &Path, contents: &str) {
    let Some(parent) = path.parent() else {
        return;
    };
    if !parent.as_os_str().is_empty() {
        let _ = fs::create_dir_all(parent);
    }
    let Some(file_name) = path.file_name() else {
        return;
    };
    let temp = parent.join(format!(
        "{}.tmp.{}",
        file_name.to_string_lossy(),
        std::process::id()
    ));
    if fs::write(&temp, contents.as_bytes()).is_err() {
        let _ = fs::remove_file(&temp);
        return;
    }
    if fs::rename(&temp, path).is_err() {
        let _ = fs::remove_file(&temp);
    }
}

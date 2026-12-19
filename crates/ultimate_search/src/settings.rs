use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use rg_search_core::read_ini_if_exists;

use crate::open::ResolvedEditor;

pub struct Startup {
    pub root: String,
    pub pattern: String,
    pub auto_start: bool,
    pub editor: Option<ResolvedEditor>,
    pub warning: Option<String>,
}

impl Startup {
    pub fn from_env() -> Startup {
        let mut args = std::env::args_os().skip(1);
        let first = args.next();
        let second = args.next();

        let root = resolve_root(first.as_deref());
        let pattern = second
            .map(|arg| arg.to_string_lossy().into_owned())
            .unwrap_or_default();
        let auto_start = !pattern.is_empty();

        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let settings_path = exe_dir.map(|dir| dir.join("UltimateSearch.ini"));

        let mut warnings = Vec::new();
        let mut editor_command = None;
        if let Some(path) = &settings_path {
            match read_ini_if_exists(path) {
                Ok(Some(ini)) => {
                    editor_command = ini.get_nonempty("Editor", "Command").map(str::to_owned);
                }
                Ok(None) => {}
                Err(err) => {
                    warnings.push(format!("Could not read {}: {err}", path.display()));
                }
            }
        }

        let editor = if let Some(command) = editor_command {
            match ResolvedEditor::from_template(&command) {
                Ok(editor) => Some(editor),
                Err(err) => {
                    warnings.push(format!(
                        "Invalid [Editor] Command ({err}); falling back to auto-detection."
                    ));
                    ResolvedEditor::auto_detect()
                }
            }
        } else {
            ResolvedEditor::auto_detect()
        };

        Startup {
            root,
            pattern,
            auto_start,
            editor,
            warning: (!warnings.is_empty()).then(|| warnings.join(" ")),
        }
    }
}

fn resolve_root(arg: Option<&OsStr>) -> String {
    let mut path = match arg {
        Some(arg) if !arg.is_empty() => {
            let text = arg.to_string_lossy();
            PathBuf::from(strip_quotes(&text))
        }
        _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };

    if let Ok(metadata) = fs::metadata(&path) {
        if metadata.is_file() {
            if let Some(parent) = path.parent() {
                path = parent.to_path_buf();
            }
        }
    }

    match fs::canonicalize(&path) {
        Ok(canonical) => strip_verbatim_prefix(canonical).display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

pub fn strip_quotes(text: &str) -> &str {
    let text = text.trim();
    if text.len() >= 2 && text.starts_with('"') && text.ends_with('"') {
        &text[1..text.len() - 1]
    } else {
        text
    }
}

pub fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path
}

//! Inline completion candidates and persisted per-field history.
//!
//! Candidate generation in this module is pure (aside from the explicitly
//! cached directory helpers), so the field-specific rules can be unit-tested
//! without an egui context. The app owns the caches and the loaded [`History`].

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::settings::{strip_quotes, strip_verbatim_prefix};
use crate::storage;

/// Name of the human-readable UTF-8 history file stored next to the exe
/// (or under `%LOCALAPPDATA%\RipSaw\` as a fallback).
pub const HISTORY_FILE_NAME: &str = "RipSaw.history.ini";
/// Pre-rename history file, read when no RipSaw history exists yet.
const LEGACY_HISTORY_FILE_NAME: &str = "UltimateSearch.history.ini";

/// Maximum number of remembered values per field.
pub const HISTORY_CAP: usize = 20;

/// Maximum number of directory names kept for one parent listing.
pub const DIRECTORY_ENTRY_LIMIT: usize = 512;
/// Maximum number of cached parent directory listings.
const DIRECTORY_CACHE_CAP: usize = 32;
/// Maximum number of top-level entries read for live folder context.
pub const TOP_LEVEL_ENTRY_LIMIT: usize = 512;
/// Maximum number of cached top-level root listings.
const TOP_LEVEL_CACHE_CAP: usize = 32;

/// Common generated/noise directories that are worth excluding by name.
pub const NOISE_DIR_NAMES: &[&str] = &[
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    "bin",
    "obj",
    ".git",
    ".vs",
    ".idea",
    "vendor",
    ".venv",
    "venv",
    "__pycache__",
    "coverage",
    ".next",
    ".cache",
    ".nuxt",
    ".svelte-kit",
    ".parcel-cache",
    ".turbo",
    ".gradle",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    "cmake-build-debug",
    "cmake-build-release",
    "CMakeFiles",
    ".dart_tool",
    "DerivedData",
    "tmp",
    "temp",
];

/// Cheap project-marker hints. Only top-level file existence is checked.
const PROJECT_MARKERS: &[(&str, &[&str])] = &[
    ("Cargo.toml", &["*.rs"]),
    ("package.json", &["*.js", "*.ts"]),
    ("pyproject.toml", &["*.py"]),
    ("requirements.txt", &["*.py"]),
    ("setup.py", &["*.py"]),
    ("tsconfig.json", &["*.ts"]),
    ("go.mod", &["*.go"]),
    ("pom.xml", &["*.java"]),
    ("build.gradle", &["*.java"]),
    ("Gemfile", &["*.rb"]),
    ("composer.json", &["*.php"]),
];

/// The five fields that participate in inline completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HistoryField {
    Find,
    Folder,
    FileName,
    Include,
    Exclude,
}

const ALL_FIELDS: [HistoryField; 5] = [
    HistoryField::Find,
    HistoryField::Folder,
    HistoryField::FileName,
    HistoryField::Include,
    HistoryField::Exclude,
];

impl HistoryField {
    fn section(self) -> &'static str {
        match self {
            HistoryField::Find => "Find",
            HistoryField::Folder => "Folder",
            HistoryField::FileName => "FileName",
            HistoryField::Include => "Include",
            HistoryField::Exclude => "Exclude",
        }
    }

    fn from_section(name: &str) -> Option<Self> {
        ALL_FIELDS.into_iter().find(|field| field.section() == name)
    }

    fn case_insensitive(self) -> bool {
        !matches!(self, HistoryField::Find)
    }
}

/// Per-field recent values. Most recent values come first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    find: Vec<String>,
    folder: Vec<String>,
    file_name: Vec<String>,
    include: Vec<String>,
    exclude: Vec<String>,
}

impl History {
    pub fn entries(&self, field: HistoryField) -> &[String] {
        match field {
            HistoryField::Find => &self.find,
            HistoryField::Folder => &self.folder,
            HistoryField::FileName => &self.file_name,
            HistoryField::Include => &self.include,
            HistoryField::Exclude => &self.exclude,
        }
    }

    /// Total number of remembered values across all fields.
    pub fn total_entries(&self) -> usize {
        ALL_FIELDS
            .into_iter()
            .map(|field| self.entries(field).len())
            .sum()
    }

    fn entries_mut(&mut self, field: HistoryField) -> &mut Vec<String> {
        match field {
            HistoryField::Find => &mut self.find,
            HistoryField::Folder => &mut self.folder,
            HistoryField::FileName => &mut self.file_name,
            HistoryField::Include => &mut self.include,
            HistoryField::Exclude => &mut self.exclude,
        }
    }

    /// Record one value, moving an existing entry to the front.
    ///
    /// Returns `true` when the history changed and should be persisted.
    pub fn record(&mut self, field: HistoryField, value: &str) -> bool {
        if value.trim().is_empty() {
            return false;
        }
        let entries = self.entries_mut(field);
        let key = normalized_key(field, value);
        let existing = entries
            .iter()
            .position(|entry| normalized_key(field, entry) == key);
        let unchanged = existing == Some(0);
        if let Some(index) = existing {
            entries.remove(index);
        }
        entries.insert(0, value.to_owned());
        entries.truncate(HISTORY_CAP);
        !unchanged
    }

    /// Record the inputs of a search that actually started.
    pub fn record_search(
        &mut self,
        find: &str,
        folder: &str,
        file_name: &str,
        include: &str,
        exclude: &str,
    ) -> bool {
        let mut changed = false;
        changed |= self.record(HistoryField::Find, find);
        changed |= self.record(HistoryField::Folder, folder);
        // Insert in reverse so the tokens keep their field order at the front.
        for token in split_glob_tokens(file_name).into_iter().rev() {
            changed |= self.record(HistoryField::FileName, &token);
        }
        for token in split_glob_tokens(include).into_iter().rev() {
            changed |= self.record(HistoryField::Include, &token);
        }
        for token in split_glob_tokens(exclude).into_iter().rev() {
            changed |= self.record(HistoryField::Exclude, &token);
        }
        changed
    }

    pub fn serialize(&self) -> String {
        let mut out =
            String::from("# RipSaw suggestion history (UTF-8, one escaped value per line)\n");
        for field in ALL_FIELDS {
            out.push('[');
            out.push_str(field.section());
            out.push_str("]\n");
            for value in self.entries(field) {
                out.push_str("entry=");
                out.push_str(&escape_value(value));
                out.push('\n');
            }
        }
        out
    }

    pub fn parse(text: &str) -> History {
        let mut history = History::default();
        let mut current: Option<HistoryField> = None;
        for raw_line in text.lines() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            {
                current = HistoryField::from_section(name);
                continue;
            }
            let Some(field) = current else {
                continue;
            };
            let Some(rest) = line.strip_prefix("entry=") else {
                continue;
            };
            let Some(value) = unescape_value(rest) else {
                continue;
            };
            if value.trim().is_empty() {
                continue;
            }
            let entries = history.entries_mut(field);
            let key = normalized_key(field, &value);
            if entries
                .iter()
                .any(|entry| normalized_key(field, entry) == key)
            {
                continue;
            }
            if entries.len() >= HISTORY_CAP {
                continue;
            }
            entries.push(value);
        }
        history
    }

    /// Load history, treating any I/O or encoding problem as an empty history.
    pub fn load(path: &Path) -> History {
        match fs::read_to_string(path) {
            Ok(text) => History::parse(&text),
            Err(_) => History::default(),
        }
    }

    /// Persist atomically, ignoring all I/O errors.
    pub fn save(&self, path: &Path) {
        let contents = self.serialize();
        storage::write_atomic(path, &contents);
    }
}

fn normalized_key(field: HistoryField, value: &str) -> String {
    if field.case_insensitive() {
        value.to_lowercase()
    } else {
        value.to_owned()
    }
}

/// Split a multi-glob field exactly like the search core: `;`, `,`, CR, LF,
/// then trim each segment and discard empty ones.
pub fn split_glob_tokens(value: &str) -> Vec<String> {
    value
        .split([';', ',', '\n', '\r'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Resolve the single history file used for loads and writes.
///
/// The directory containing the executable is preferred when a probe file can
/// be created there. Otherwise the `%LOCALAPPDATA%\RipSaw` fallback is
/// used. Both paths are injected so tests never touch the real environment.
pub fn resolve_history_path(
    exe_dir: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Option<PathBuf> {
    storage::resolve_state_path(HISTORY_FILE_NAME, exe_dir, local_app_data)
}

fn resolve_legacy_history_path(
    exe_dir: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Option<PathBuf> {
    storage::resolve_legacy_state_path(LEGACY_HISTORY_FILE_NAME, exe_dir, local_app_data)
}

fn resolve_history_paths(
    exe_dir: Option<&Path>,
    local_app_data: Option<&Path>,
) -> (Option<PathBuf>, Option<PathBuf>) {
    (
        resolve_history_path(exe_dir, local_app_data),
        resolve_legacy_history_path(exe_dir, local_app_data),
    )
}

/// Load the current history file, or the pre-rename file when the current one
/// does not exist. A corrupt current file stays authoritative and loads empty.
fn load_history_with_fallback(primary: Option<&Path>, legacy: Option<&Path>) -> History {
    if let Some(path) = primary {
        if path.is_file() {
            return History::load(path);
        }
    }
    legacy.map(History::load).unwrap_or_default()
}

/// Load the production history, checking the RipSaw location before the legacy
/// UltimateSearch location.
pub fn default_history() -> History {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let (primary, legacy) = resolve_history_paths(exe_dir.as_deref(), local_app_data.as_deref());
    load_history_with_fallback(primary.as_deref(), legacy.as_deref())
}

/// Resolve the production history path and make sure the fallback directory
/// exists. Any error leaves history persistence disabled or best-effort.
pub fn default_history_path() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let path = resolve_history_path(exe_dir.as_deref(), local_app_data.as_deref())?;
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    Some(path)
}

fn escape_value(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let first_non_space = chars
        .iter()
        .position(|ch| !ch.is_whitespace())
        .unwrap_or(chars.len());
    let last_non_space = chars
        .iter()
        .rposition(|ch| !ch.is_whitespace())
        .unwrap_or(0);
    let mut out = String::with_capacity(value.len());
    for (index, ch) in chars.iter().enumerate() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '=' => out.push_str("\\="),
            ';' => out.push_str("\\;"),
            '#' => out.push_str("\\#"),
            ' ' if index < first_non_space || index > last_non_space => out.push_str("\\s"),
            ch if ch.is_control() => {
                out.push_str(&format!("\\u{{{:x}}}", *ch as u32));
            }
            ch => out.push(*ch),
        }
    }
    out
}

fn unescape_value(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '=' => out.push('='),
            ';' => out.push(';'),
            '#' => out.push('#'),
            's' => out.push(' '),
            'u' => {
                if chars.next()? != '{' {
                    return None;
                }
                let mut hex = String::new();
                loop {
                    let ch = chars.next()?;
                    if ch == '}' {
                        break;
                    }
                    hex.push(ch);
                }
                let code = u32::from_str_radix(&hex, 16).ok()?;
                out.push(char::from_u32(code)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// A completed field value and the untyped suffix to paint as ghost text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// The full field value after accepting the suggestion.
    pub accepted: String,
    /// The untyped suffix; `accepted == current_value + ghost`.
    pub ghost: String,
}

// ---------------------------------------------------------------------------
// Find
// ---------------------------------------------------------------------------

/// Suggest a recent content pattern. Prefix matching is case-sensitive so
/// accepting never changes case-sensitive/smart-case semantics.
pub fn suggest_find(value: &str, history: &[String]) -> Option<Suggestion> {
    for candidate in history {
        if candidate.trim().is_empty() {
            continue;
        }
        let Some(ghost) = suffix_after_prefix(value, candidate) else {
            continue;
        };
        return Some(Suggestion {
            accepted: candidate.clone(),
            ghost: ghost.to_owned(),
        });
    }
    None
}

fn suffix_after_prefix<'a>(typed: &str, candidate: &'a str) -> Option<&'a str> {
    let rest = candidate.strip_prefix(typed)?;
    (!rest.is_empty()).then_some(rest)
}

fn suffix_after_case_insensitive_prefix<'a>(typed: &str, candidate: &'a str) -> Option<&'a str> {
    if typed.is_empty() {
        return (!candidate.is_empty()).then_some(candidate);
    }
    let mut candidates = candidate.char_indices();
    for typed_char in typed.chars() {
        let (_, candidate_char) = candidates.next()?;
        if !chars_eq_ignore_case(typed_char, candidate_char) {
            return None;
        }
    }
    let next_index = candidates
        .next()
        .map(|(index, _)| index)
        .unwrap_or(candidate.len());
    (next_index < candidate.len()).then_some(&candidate[next_index..])
}

fn chars_eq_ignore_case(left: char, right: char) -> bool {
    left == right || left.to_lowercase().eq(right.to_lowercase())
}

// ---------------------------------------------------------------------------
// Search folder
// ---------------------------------------------------------------------------

struct RootInput<'a> {
    /// Path portion without surrounding quotes.
    path: &'a str,
    /// The field starts with an opening quote that has not been closed yet.
    quoted_open: bool,
    /// The value is a closed quoted path or contains a stray quote; do not
    /// emit a suggestion because appending would produce an invalid path.
    closed: bool,
}

fn root_input(value: &str) -> RootInput<'_> {
    if let Some(rest) = value.strip_prefix('"') {
        if value.len() >= 2 && rest.ends_with('"') {
            return RootInput {
                path: &rest[..rest.len().saturating_sub(1)],
                quoted_open: false,
                closed: true,
            };
        }
        if rest.contains('"') {
            return RootInput {
                path: "",
                quoted_open: false,
                closed: true,
            };
        }
        return RootInput {
            path: rest,
            quoted_open: true,
            closed: false,
        };
    }
    if value.contains('"') {
        return RootInput {
            path: "",
            quoted_open: false,
            closed: true,
        };
    }
    RootInput {
        path: value,
        quoted_open: false,
        closed: false,
    }
}

fn root_suggestion(value: &str, input: &RootInput<'_>, path_candidate: &str) -> Option<Suggestion> {
    let suffix = suffix_after_case_insensitive_prefix(input.path, path_candidate)?;
    let mut ghost = suffix.to_owned();
    if input.quoted_open {
        ghost.push('"');
    }
    let accepted = format!("{value}{ghost}");
    Some(Suggestion { accepted, ghost })
}

/// Suggest a recent search folder first, then a live directory completion.
///
/// `refresh` forces the cached parent listing to be re-read (focus gain or a
/// relevant root change); a parent change always refreshes.
pub fn suggest_search_folder(
    value: &str,
    history: &[String],
    cache: &mut DirectoryCache,
    refresh: bool,
) -> Option<Suggestion> {
    let input = root_input(value);
    if input.closed {
        return None;
    }
    for candidate in history {
        if candidate.trim().is_empty() {
            continue;
        }
        if let Some(suggestion) = root_suggestion(value, &input, candidate) {
            return Some(suggestion);
        }
    }
    if input.path.is_empty() {
        return None;
    }
    let last_separator = input
        .path
        .char_indices()
        .rev()
        .find(|(_, ch)| matches!(ch, '\\' | '/'));
    let (parent_text, typed_component, separator) = match last_separator {
        Some((index, separator)) => (&input.path[..=index], &input.path[index + 1..], separator),
        None => ("", input.path, std::path::MAIN_SEPARATOR),
    };
    let parent_path = if parent_text.is_empty() {
        PathBuf::from(".")
    } else {
        PathBuf::from(parent_text)
    };
    let names = cache.listing(&parent_path, refresh);
    for name in names {
        if !typed_component.is_empty() && !starts_with_ignore_case(name, typed_component) {
            continue;
        }
        let candidate = format!("{parent_text}{name}{separator}");
        if let Some(suggestion) = root_suggestion(value, &input, &candidate) {
            return Some(suggestion);
        }
    }
    None
}

fn starts_with_ignore_case(candidate: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return true;
    }
    let mut candidate_chars = candidate.chars();
    for prefix_char in prefix.chars() {
        let Some(candidate_char) = candidate_chars.next() else {
            return false;
        };
        if !chars_eq_ignore_case(prefix_char, candidate_char) {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Multi-glob fields
// ---------------------------------------------------------------------------

/// The active (last) segment of a multi-glob field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlobSegment<'a> {
    /// A non-empty active segment has trailing whitespace; hide suggestions.
    Hidden,
    /// The active segment is empty (including a whitespace-only segment that
    /// follows separators); `prefix` includes separators and whitespace.
    Empty { prefix: &'a str },
    /// The active segment has non-whitespace content without trailing space.
    Typed { prefix: &'a str, typed: &'a str },
}

/// Find the active last segment while preserving separators and leading
/// whitespace.
pub fn active_glob_segment(value: &str) -> GlobSegment<'_> {
    let last_separator = value
        .char_indices()
        .rev()
        .find(|(_, ch)| matches!(ch, ';' | ',' | '\n' | '\r'));
    let (separator_prefix, active) = match last_separator {
        Some((index, _)) => (&value[..=index], &value[index + 1..]),
        None => ("", value),
    };
    let leading_bytes = active
        .char_indices()
        .find(|(_, ch)| !ch.is_whitespace())
        .map_or(active.len(), |(index, _)| index);
    let base_len = separator_prefix.len() + leading_bytes;
    let base = &value[..base_len];
    let rest = &active[leading_bytes..];
    if rest.is_empty() {
        return GlobSegment::Empty { prefix: base };
    }
    if rest.chars().last().is_some_and(char::is_whitespace) {
        return GlobSegment::Hidden;
    }
    GlobSegment::Typed {
        prefix: base,
        typed: rest,
    }
}

/// Validate a glob token using the same glob compiler as the search core.
pub fn is_valid_glob_token(token: &str) -> bool {
    rg_search_core::is_valid_glob_token(token)
}

#[derive(Clone, Debug)]
struct GlobCandidate {
    token: String,
    key: String,
    ghost_len: usize,
}

fn glob_candidate(token: &str, typed: &str) -> Option<GlobCandidate> {
    if token.trim().is_empty() || token != token.trim() {
        return None;
    }
    if !is_valid_glob_token(token) {
        return None;
    }
    let suffix = suffix_after_case_insensitive_prefix(typed, token)?;
    Some(GlobCandidate {
        token: token.to_owned(),
        key: token.to_lowercase(),
        ghost_len: suffix.chars().count(),
    })
}

fn collect_glob_group<'a>(
    tokens: impl IntoIterator<Item = &'a String>,
    typed: &str,
) -> Vec<GlobCandidate> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for token in tokens {
        let Some(candidate) = glob_candidate(token, typed) else {
            continue;
        };
        if seen.insert(candidate.key.clone()) {
            out.push(candidate);
        }
    }
    out
}

/// Ranked, deduplicated candidate tokens for a multi-glob field.
///
/// `live_first` puts live folder context before history (used by Exclude).
pub fn glob_candidate_tokens(
    value: &str,
    history: &[String],
    live: &[String],
    live_first: bool,
) -> Vec<String> {
    let typed = match active_glob_segment(value) {
        GlobSegment::Hidden => return Vec::new(),
        GlobSegment::Empty { .. } => "",
        GlobSegment::Typed { typed, .. } => typed,
    };
    let history_candidates = collect_glob_group(history.iter(), typed);
    let mut live_candidates = collect_glob_group(live.iter(), typed);
    live_candidates.sort_by(|left, right| {
        left.ghost_len
            .cmp(&right.ghost_len)
            .then_with(|| left.key.cmp(&right.key))
            .then_with(|| left.token.cmp(&right.token))
    });
    let ordered = if live_first {
        live_candidates.into_iter().chain(history_candidates)
    } else {
        history_candidates.into_iter().chain(live_candidates)
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for candidate in ordered {
        if seen.insert(candidate.key) {
            out.push(candidate.token);
        }
    }
    out
}

/// Suggest a glob token for the active segment of a multi-glob field.
pub fn suggest_glob(
    value: &str,
    history: &[String],
    live: &[String],
    live_first: bool,
) -> Option<Suggestion> {
    let tokens = glob_candidate_tokens(value, history, live, live_first);
    let token = tokens.first()?;
    let typed = match active_glob_segment(value) {
        GlobSegment::Hidden => return None,
        GlobSegment::Empty { .. } => "",
        GlobSegment::Typed { typed, .. } => typed,
    };
    let ghost = suffix_after_case_insensitive_prefix(typed, token)?.to_owned();
    let accepted = format!("{value}{ghost}");
    Some(Suggestion { accepted, ghost })
}

// ---------------------------------------------------------------------------
// Live context helpers
// ---------------------------------------------------------------------------

/// Turn result file extensions into glob tokens such as `*.rs`.
pub fn extension_glob_tokens<'a>(extensions: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for extension in extensions {
        if extension.is_empty()
            || extension
                .chars()
                .any(|ch| matches!(ch, '*' | '?' | '[' | ']' | '{' | '}' | '/' | '\\'))
        {
            continue;
        }
        let token = format!("*.{}", extension.to_lowercase());
        if !is_valid_glob_token(&token) {
            continue;
        }
        if seen.insert(token.to_lowercase()) {
            out.push(token);
        }
    }
    out.sort_by_cached_key(|token| (token.to_lowercase(), token.clone()));
    out
}

/// Cheap project-marker hints derived from existing top-level file names.
pub fn marker_globs<'a>(file_names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let existing: HashSet<String> = file_names
        .into_iter()
        .map(|name| name.to_lowercase())
        .collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (marker, globs) in PROJECT_MARKERS {
        if !existing.contains(&marker.to_lowercase()) {
            continue;
        }
        for glob in *globs {
            if is_valid_glob_token(glob) && seen.insert(glob.to_lowercase()) {
                out.push((*glob).to_owned());
            }
        }
    }
    out.sort_by_cached_key(|token| (token.to_lowercase(), token.clone()));
    out
}

/// Existing top-level directories whose names are common generated/noise
/// folders. Names are returned in their on-disk casing.
pub fn noise_dir_candidates<'a>(dir_names: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let noise: HashSet<String> = NOISE_DIR_NAMES
        .iter()
        .map(|name| name.to_lowercase())
        .collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for name in dir_names {
        if name.trim().is_empty() {
            continue;
        }
        let key = name.to_lowercase();
        if noise.contains(&key) && seen.insert(key) {
            out.push(name.to_owned());
        }
    }
    out.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    out
}

/// Expansion of the current Search folder field and the result-derived
/// extension permission.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveRootContext {
    /// The Search folder field resolved to an existing directory.
    pub field_root: Option<PathBuf>,
    /// The folder field if valid, otherwise the last searched root.
    pub effective_root: Option<PathBuf>,
    /// Result extensions may only be used when the folder field itself matches
    /// the root of the current results.
    pub extensions_allowed: bool,
}

fn canonical_existing_dir(path: &Path) -> Option<PathBuf> {
    if !fs::metadata(path)
        .map(|meta| meta.is_dir())
        .unwrap_or(false)
    {
        return None;
    }
    let canonical = fs::canonicalize(path)
        .unwrap_or_else(|_| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
    Some(strip_verbatim_prefix(canonical))
}

fn resolve_existing_dir(raw: &str) -> Option<PathBuf> {
    let trimmed = strip_quotes(raw.trim());
    if trimmed.is_empty() {
        return None;
    }
    canonical_existing_dir(Path::new(trimmed))
}

/// Resolve live context for the glob fields. Invalid/unreadable roots simply
/// produce no live context.
pub fn resolve_live_context(root_field: &str, result_root: Option<&Path>) -> LiveRootContext {
    let field_root = resolve_existing_dir(root_field);
    let result_root = result_root.and_then(canonical_existing_dir);
    let effective_root = field_root.clone().or_else(|| result_root.clone());
    let extensions_allowed = match (&field_root, &result_root) {
        (Some(field), Some(result)) => field == result,
        _ => false,
    };
    LiveRootContext {
        field_root,
        effective_root,
        extensions_allowed,
    }
}

/// Cache of the live-root resolution keyed by the folder field and result root.
#[derive(Default)]
pub struct LiveRootCache {
    key: Option<(String, Option<PathBuf>)>,
    context: LiveRootContext,
}

impl LiveRootCache {
    pub fn resolve(
        &mut self,
        root_field: &str,
        result_root: Option<&Path>,
        refresh: bool,
    ) -> &LiveRootContext {
        let result_key = result_root.map(Path::to_path_buf);
        let same = self
            .key
            .as_ref()
            .is_some_and(|(root, result)| root == root_field && result == &result_key);
        if refresh || !same {
            self.context = resolve_live_context(root_field, result_root);
            self.key = Some((root_field.to_owned(), result_key));
        }
        &self.context
    }
}

// ---------------------------------------------------------------------------
// Cached directory listings
// ---------------------------------------------------------------------------

/// Read at most `limit` child directory names. Unreadable or missing
/// directories yield an empty list. Names are sorted case-insensitively.
pub fn read_directory_names(parent: &Path, limit: usize) -> Vec<String> {
    let mut names = Vec::new();
    if limit == 0 {
        return names;
    }
    let Ok(entries) = fs::read_dir(parent) else {
        return names;
    };
    for entry in entries.flatten() {
        if names.len() >= limit {
            break;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let is_dir = if file_type.is_dir() {
            true
        } else if file_type.is_symlink() {
            fs::metadata(entry.path())
                .map(|meta| meta.is_dir())
                .unwrap_or(false)
        } else {
            false
        };
        if is_dir {
            if let Some(name) = entry.file_name().to_str() {
                names.push(name.to_owned());
            }
        }
    }
    names.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    names
}

/// Per-parent directory-name cache used by Search folder completion.
pub struct DirectoryCache {
    entry_limit: usize,
    max_parents: usize,
    listings: HashMap<PathBuf, Vec<String>>,
    last_parent: Option<PathBuf>,
}

impl Default for DirectoryCache {
    fn default() -> Self {
        Self::new()
    }
}

impl DirectoryCache {
    pub fn new() -> Self {
        Self::with_limits(DIRECTORY_ENTRY_LIMIT, DIRECTORY_CACHE_CAP)
    }

    pub fn with_limits(entry_limit: usize, max_parents: usize) -> Self {
        Self {
            entry_limit,
            max_parents: max_parents.max(1),
            listings: HashMap::new(),
            last_parent: None,
        }
    }

    /// Return the cached listing. It is refreshed on `refresh`, when the parent
    /// changes, or when the parent has not been cached yet.
    pub fn listing(&mut self, parent: &Path, refresh: bool) -> &[String] {
        let parent_changed = self.last_parent.as_deref() != Some(parent);
        if refresh || parent_changed || !self.listings.contains_key(parent) {
            if !self.listings.contains_key(parent) && self.listings.len() >= self.max_parents {
                self.listings.clear();
            }
            let names = read_directory_names(parent, self.entry_limit);
            self.listings.insert(parent.to_path_buf(), names);
        }
        self.last_parent = Some(parent.to_path_buf());
        self.listings.get(parent).map(Vec::as_slice).unwrap_or(&[])
    }
}

/// Top-level entries of a folder: subdirectory names and file names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TopLevelListing {
    pub dirs: Vec<String>,
    pub files: Vec<String>,
}

/// Read at most `limit` top-level entries.
pub fn read_top_level(root: &Path, limit: usize) -> TopLevelListing {
    let mut listing = TopLevelListing::default();
    if limit == 0 {
        return listing;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return listing;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        if count >= limit {
            break;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        count += 1;
        if file_type.is_dir() {
            listing.dirs.push(name);
        } else if file_type.is_file() {
            listing.files.push(name);
        } else if file_type.is_symlink() {
            match fs::metadata(entry.path()) {
                Ok(meta) if meta.is_dir() => listing.dirs.push(name),
                Ok(meta) if meta.is_file() => listing.files.push(name),
                _ => {}
            }
        }
    }
    listing
        .dirs
        .sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    listing
        .files
        .sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    listing
}

/// Per-root cache of top-level directory/file names.
pub struct TopLevelCache {
    entry_limit: usize,
    max_roots: usize,
    listings: HashMap<PathBuf, TopLevelListing>,
    last_root: Option<PathBuf>,
}

impl Default for TopLevelCache {
    fn default() -> Self {
        Self::new()
    }
}

impl TopLevelCache {
    pub fn new() -> Self {
        Self::with_limits(TOP_LEVEL_ENTRY_LIMIT, TOP_LEVEL_CACHE_CAP)
    }

    pub fn with_limits(entry_limit: usize, max_roots: usize) -> Self {
        Self {
            entry_limit,
            max_roots: max_roots.max(1),
            listings: HashMap::new(),
            last_root: None,
        }
    }

    pub fn listing(&mut self, root: &Path, refresh: bool) -> &TopLevelListing {
        let root_changed = self.last_root.as_deref() != Some(root);
        if refresh || root_changed || !self.listings.contains_key(root) {
            if !self.listings.contains_key(root) && self.listings.len() >= self.max_roots {
                self.listings.clear();
            }
            let listing = read_top_level(root, self.entry_limit);
            self.listings.insert(root.to_path_buf(), listing);
        }
        self.last_root = Some(root.to_path_buf());
        self.listings
            .get(root)
            .expect("top-level listing inserted above")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history_entries(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn find_prefix_matching_is_case_sensitive() {
        let history = history_entries(&["Needle", "needle", "Other"]);
        let lower = suggest_find("nee", &history).unwrap();
        assert_eq!(lower.accepted, "needle");
        assert_eq!(lower.ghost, "dle");

        let upper = suggest_find("Nee", &history).unwrap();
        assert_eq!(upper.accepted, "Needle");
        assert_eq!(upper.ghost, "dle");

        assert!(suggest_find("NEE", &history).is_none());
        assert!(suggest_find("needle", &history).is_none());
    }

    #[test]
    fn find_empty_value_offers_newest_history_entry() {
        let history = history_entries(&["newest", "older"]);
        let suggestion = suggest_find("", &history).unwrap();
        assert_eq!(suggestion.accepted, "newest");
        assert_eq!(suggestion.ghost, "newest");
        assert!(suggest_find("", &[]).is_none());
        assert!(suggest_find("x", &history_entries(&["  "])).is_none());
    }

    #[test]
    fn glob_segment_analysis_preserves_separators_and_whitespace() {
        assert_eq!(
            active_glob_segment("*.rs;  *.t"),
            GlobSegment::Typed {
                prefix: "*.rs;  ",
                typed: "*.t"
            }
        );
        assert_eq!(
            active_glob_segment("*.rs;  "),
            GlobSegment::Empty { prefix: "*.rs;  " }
        );
        assert_eq!(
            active_glob_segment("*.rs;"),
            GlobSegment::Empty { prefix: "*.rs;" }
        );
        assert_eq!(
            active_glob_segment("  *.r"),
            GlobSegment::Typed {
                prefix: "  ",
                typed: "*.r"
            }
        );
        assert_eq!(active_glob_segment(""), GlobSegment::Empty { prefix: "" });
        assert_eq!(active_glob_segment("*.rs "), GlobSegment::Hidden);
        assert_eq!(active_glob_segment("*.rs;  *.t "), GlobSegment::Hidden);
        assert_eq!(active_glob_segment("*.rs\t"), GlobSegment::Hidden);
    }

    #[test]
    fn glob_completion_only_replaces_the_active_segment() {
        let history = history_entries(&["*.toml", "*.rs"]);
        let live = history_entries(&["*.rs", "*.md"]);
        let suggestion = suggest_glob("*.rs; *.t", &history, &live, false).unwrap();
        assert_eq!(suggestion.accepted, "*.rs; *.toml");
        assert_eq!(suggestion.ghost, "oml");

        let suggestion = suggest_glob("*.rs;  ", &history, &live, false).unwrap();
        assert_eq!(suggestion.accepted, "*.rs;  *.toml");
        assert_eq!(suggestion.ghost, "*.toml");

        let suggestion = suggest_glob("   *.r", &history, &live, false).unwrap();
        assert_eq!(suggestion.accepted, "   *.rs");
        assert_eq!(suggestion.ghost, "s");

        assert!(suggest_glob("*.rs; *.t ", &history, &live, false).is_none());
        assert!(suggest_glob("*.rs;  ", &[], &[], false).is_none());
    }

    #[test]
    fn glob_ranking_live_first_for_exclude_and_tie_breaks() {
        let live = history_entries(&["*.md", "*.rs", "*.c"]);
        assert_eq!(suggest_glob("", &[], &live, false).unwrap().accepted, "*.c");
        assert_eq!(suggest_glob("", &[], &live, true).unwrap().accepted, "*.c");
        let history = history_entries(&["*.toml"]);
        assert_eq!(
            suggest_glob("", &history, &live, false).unwrap().accepted,
            "*.toml"
        );
        assert_eq!(
            suggest_glob("", &history, &live, true).unwrap().accepted,
            "*.c"
        );
    }

    #[test]
    fn glob_dedup_is_case_insensitive_and_skips_invalid_or_current() {
        let history = history_entries(&["*.RS"]);
        let live = history_entries(&["*.rs", "*.rsx", "[", "  "]);
        let tokens = glob_candidate_tokens("", &history, &live, false);
        assert_eq!(tokens, vec!["*.RS", "*.rsx"]);
        let suggestion = suggest_glob("", &history, &live, false).unwrap();
        assert_eq!(suggestion.accepted, "*.RS");

        assert!(suggest_glob("*.rs", &history_entries(&["*.rs"]), &[], false).is_none());
        assert!(suggest_glob("", &history_entries(&["["]), &[], false).is_none());
    }

    #[test]
    fn history_recording_caps_deduplicates_and_moves_to_front() {
        let mut history = History::default();
        for index in 0..25 {
            history.record(HistoryField::Find, &format!("pattern-{index}"));
        }
        assert_eq!(history.entries(HistoryField::Find).len(), HISTORY_CAP);
        assert_eq!(history.entries(HistoryField::Find)[0], "pattern-24");
        assert_eq!(
            history.entries(HistoryField::Find)[HISTORY_CAP - 1],
            "pattern-5"
        );

        let changed = history.record(HistoryField::Find, "pattern-10");
        assert!(changed);
        assert_eq!(history.entries(HistoryField::Find)[0], "pattern-10");
        assert_eq!(history.entries(HistoryField::Find).len(), HISTORY_CAP);
        assert!(!history.record(HistoryField::Find, "pattern-10"));

        // Find is case-sensitive; paths and globs are case-insensitive.
        history.record(HistoryField::Find, "Case");
        assert!(history.record(HistoryField::Find, "case"));
        assert_eq!(history.entries(HistoryField::Find)[0], "case");
        assert_eq!(history.entries(HistoryField::Find)[1], "Case");
        assert!(history.record(HistoryField::Folder, "C:\\Data"));
        assert!(history.record(HistoryField::Folder, "C:\\Other"));
        assert!(history.record(HistoryField::Folder, "c:\\data"));
        assert_eq!(history.entries(HistoryField::Folder).len(), 2);
        assert_eq!(history.entries(HistoryField::Folder)[0], "c:\\data");
        assert_eq!(history.entries(HistoryField::Folder)[1], "C:\\Other");
        assert!(history.record(HistoryField::Include, "*.RS"));
        assert!(history.record(HistoryField::Include, "*.toml"));
        assert!(history.record(HistoryField::Include, "*.rs"));
        assert_eq!(history.entries(HistoryField::Include).len(), 2);
        assert_eq!(history.entries(HistoryField::Include)[0], "*.rs");
        assert_eq!(history.entries(HistoryField::Include)[1], "*.toml");
    }

    #[test]
    fn history_records_only_nonempty_glob_tokens() {
        let mut history = History::default();
        history.record_search(
            "",
            "C:\\Root",
            "*.rs;  , *.toml\n*.md\r*.txt",
            " src ; ",
            "target, build",
        );
        assert!(history.entries(HistoryField::Find).is_empty());
        assert_eq!(
            history.entries(HistoryField::FileName),
            &history_entries(&["*.rs", "*.toml", "*.md", "*.txt"])
        );
        assert_eq!(
            history.entries(HistoryField::Include),
            &history_entries(&["src"])
        );
        assert_eq!(
            history.entries(HistoryField::Exclude),
            &history_entries(&["target", "build"])
        );
        assert_eq!(
            history.entries(HistoryField::Folder),
            &history_entries(&["C:\\Root"])
        );
    }

    #[test]
    fn history_round_trips_escaped_values() {
        let mut history = History::default();
        let values = [
            "plain",
            "with=equals",
            "with;semicolon",
            "#leading-hash",
            "  leading and trailing  ",
            "unicode: caf\u{e9} \u{1f600}",
            "back\\slash",
            "line\nbreak\ttab",
        ];
        for value in values {
            history.record(HistoryField::Find, value);
        }
        history.record(HistoryField::FileName, "*.rs");
        history.record(HistoryField::FileName, "  spaced token  ");
        let serialized = history.serialize();
        assert!(serialized.contains("[Find]"));
        assert!(serialized.contains("entry="));
        assert_eq!(History::parse(&serialized), history);
    }

    #[test]
    fn corrupt_history_lines_are_ignored() {
        let parsed = History::parse(
            "garbage\n[Find]\nentry=good\nentry=\\u{zz}\nentry=bad\\q\n[Unknown]\nentry=x\n[FileName]\nentry=*.rs\n",
        );
        assert_eq!(
            parsed.entries(HistoryField::Find),
            &history_entries(&["good"])
        );
        assert_eq!(
            parsed.entries(HistoryField::FileName),
            &history_entries(&["*.rs"])
        );
    }

    #[test]
    fn history_save_and_load_use_a_temp_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HISTORY_FILE_NAME);
        let mut history = History::default();
        history.record(HistoryField::Find, "needle");
        history.record(HistoryField::FileName, "*.rs");
        history.save(&path);
        assert_eq!(History::load(&path), history);
        assert!(fs::read_to_string(&path).unwrap().contains("entry=needle"));
        assert!(History::load(&dir.path().join("missing.ini"))
            .entries(HistoryField::Find)
            .is_empty());
    }

    #[test]
    fn history_path_prefers_exe_dir_and_falls_back_to_local_app_data() {
        let exe_dir = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let resolved = resolve_history_path(Some(exe_dir.path()), Some(local.path())).unwrap();
        assert_eq!(resolved, exe_dir.path().join(HISTORY_FILE_NAME));

        let not_a_dir = exe_dir.path().join("file.txt");
        fs::write(&not_a_dir, "x").unwrap();
        let resolved = resolve_history_path(Some(&not_a_dir), Some(local.path())).unwrap();
        assert_eq!(
            resolved,
            local.path().join("RipSaw").join(HISTORY_FILE_NAME)
        );
        assert!(resolve_history_path(Some(&not_a_dir), None).is_none());
        assert!(resolve_history_path(None, None).is_none());
    }

    #[test]
    fn history_loads_the_legacy_file_until_a_ripsaw_file_exists() {
        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join(HISTORY_FILE_NAME);
        let legacy = dir.path().join(LEGACY_HISTORY_FILE_NAME);
        let mut old = History::default();
        old.record(HistoryField::Find, "legacy-needle");
        old.record(HistoryField::Folder, "C:\\old");
        old.save(&legacy);

        assert_eq!(
            load_history_with_fallback(Some(&primary), Some(&legacy)),
            old
        );

        let mut current = History::default();
        current.record(HistoryField::Find, "current-needle");
        current.save(&primary);
        assert_eq!(
            load_history_with_fallback(Some(&primary), Some(&legacy)),
            current
        );
    }

    #[test]
    fn history_legacy_path_uses_the_old_local_app_data_folder() {
        let exe_dir = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let not_a_dir = exe_dir.path().join("file.txt");
        fs::write(&not_a_dir, "x").unwrap();

        let (primary, legacy) = resolve_history_paths(Some(&not_a_dir), Some(local.path()));
        assert_eq!(
            primary,
            Some(local.path().join("RipSaw").join(HISTORY_FILE_NAME))
        );
        assert_eq!(
            legacy,
            Some(
                local
                    .path()
                    .join("UltimateSearch")
                    .join(LEGACY_HISTORY_FILE_NAME)
            )
        );
    }

    #[test]
    fn directory_completion_lists_dirs_with_trailing_separator() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("Alpha")).unwrap();
        fs::create_dir(dir.path().join("alpine")).unwrap();
        fs::create_dir(dir.path().join("Beta")).unwrap();
        fs::write(dir.path().join("file.txt"), "x").unwrap();
        let mut cache = DirectoryCache::new();

        let with_separator = format!("{}\\", dir.path().display());
        let suggestion = suggest_search_folder(&with_separator, &[], &mut cache, false).unwrap();
        assert_eq!(
            suggestion.ghost,
            format!("Alpha{}", std::path::MAIN_SEPARATOR)
        );
        assert!(suggestion.accepted.ends_with(std::path::MAIN_SEPARATOR));
        assert!(suggestion.accepted.contains("Alpha"));
        assert!(!suggestion.accepted.contains("file.txt"));

        let partial = format!("{}\\al", dir.path().display());
        let suggestion = suggest_search_folder(&partial, &[], &mut cache, false).unwrap();
        assert_eq!(
            suggestion.ghost,
            format!("pha{}", std::path::MAIN_SEPARATOR)
        );

        let missing = format!("{}\\missing\\chi", dir.path().display());
        assert!(suggest_search_folder(&missing, &[], &mut cache, false).is_none());
    }

    #[test]
    fn search_folder_ranking_prefers_history_then_alphabetical_dirs() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("Alpha")).unwrap();
        fs::create_dir(dir.path().join("Zebra")).unwrap();
        let parent = format!("{}\\", dir.path().display());
        let mut cache = DirectoryCache::new();
        let zebra = dir.path().join("Zebra").display().to_string();
        let history = history_entries(&[&zebra]);
        let suggestion = suggest_search_folder(&parent, &history, &mut cache, false).unwrap();
        assert_eq!(suggestion.ghost, "Zebra");
        assert_eq!(suggestion.accepted, zebra);

        let suggestion = suggest_search_folder(&parent, &[], &mut cache, false).unwrap();
        assert_eq!(
            suggestion.ghost,
            format!("Alpha{}", std::path::MAIN_SEPARATOR)
        );
    }

    #[test]
    fn search_folder_history_matching_is_case_insensitive_on_paths() {
        let history = history_entries(&["C:\\Data\\Projects"]);
        let mut cache = DirectoryCache::new();
        let suggestion =
            suggest_search_folder("c:\\data\\pro", &history, &mut cache, false).unwrap();
        assert_eq!(suggestion.accepted, "c:\\data\\projects");
        assert_eq!(suggestion.ghost, "jects");
    }

    #[test]
    fn quoted_paths_never_produce_incomplete_suggestions() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("Alpha")).unwrap();
        let mut cache = DirectoryCache::new();

        let open = format!("\"{}\\al", dir.path().display());
        let suggestion = suggest_search_folder(&open, &[], &mut cache, false).unwrap();
        assert_eq!(
            suggestion.ghost,
            format!("pha{}\"", std::path::MAIN_SEPARATOR)
        );
        assert!(suggestion.accepted.starts_with('"'));
        assert!(suggestion.accepted.ends_with('"'));

        let closed = format!("\"{}\"", dir.path().display());
        assert!(suggest_search_folder(&closed, &[], &mut cache, false).is_none());
        let stray = format!("{}\"", dir.path().display());
        assert!(suggest_search_folder(&stray, &[], &mut cache, false).is_none());
    }

    #[test]
    fn directory_cache_refreshes_only_when_requested_or_parent_changes() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("parent");
        fs::create_dir(&parent).unwrap();
        fs::create_dir(parent.join("one")).unwrap();
        let mut cache = DirectoryCache::new();
        assert_eq!(cache.listing(&parent, false), ["one"]);
        fs::create_dir(parent.join("two")).unwrap();
        // Same parent, no refresh: cached listing is reused without a new scan.
        assert_eq!(cache.listing(&parent, false), ["one"]);
        assert_eq!(cache.listing(&parent, true), ["one", "two"]);

        let other = dir.path().join("other");
        fs::create_dir(&other).unwrap();
        fs::create_dir(other.join("child")).unwrap();
        assert_eq!(cache.listing(&other, false), ["child"]);
    }

    #[test]
    fn directory_cache_has_a_bounded_entry_limit() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..8 {
            fs::create_dir(dir.path().join(format!("d{index}"))).unwrap();
        }
        let mut cache = DirectoryCache::with_limits(3, 2);
        let listing = cache.listing(dir.path(), false);
        assert_eq!(listing.len(), 3);
        assert_eq!(listing, ["d0", "d1", "d2"]);
    }

    #[test]
    fn live_glob_helpers_filter_to_existing_context() {
        assert_eq!(
            extension_glob_tokens(["rs", "md", "RS", "x y", "["]),
            vec!["*.md", "*.rs", "*.x y"]
        );
        assert_eq!(marker_globs(["Cargo.toml", "README.md"]), vec!["*.rs"]);
        assert_eq!(marker_globs(["package.json"]), vec!["*.js", "*.ts"]);
        assert_eq!(
            noise_dir_candidates(["target", "src", "node_modules", ".git"]),
            vec![".git", "node_modules", "target"]
        );
    }

    #[test]
    fn live_root_uses_field_folder_then_last_root_and_gates_extensions() {
        let field = tempfile::tempdir().unwrap();
        let result = tempfile::tempdir().unwrap();
        let field_text = field.path().display().to_string();
        let field_canonical = strip_verbatim_prefix(fs::canonicalize(field.path()).unwrap());
        let result_path = strip_verbatim_prefix(fs::canonicalize(result.path()).unwrap());

        let same = resolve_live_context(
            &format!("\"{}\"", field.path().display()),
            Some(field_canonical.as_path()),
        );
        assert_eq!(same.field_root.as_deref(), Some(field_canonical.as_path()));
        assert_eq!(same.effective_root, same.field_root);
        assert!(same.extensions_allowed);

        let fallback =
            resolve_live_context("Z:\\definitely-not-a-folder", Some(result_path.as_path()));
        assert!(fallback.field_root.is_none());
        assert_eq!(
            fallback.effective_root.as_deref(),
            Some(result_path.as_path())
        );
        assert!(!fallback.extensions_allowed);

        let different = resolve_live_context(&field_text, Some(result_path.as_path()));
        assert!(different.field_root.is_some());
        assert_eq!(different.effective_root, different.field_root);
        assert!(!different.extensions_allowed);

        let invalid = resolve_live_context("Z:\\definitely-not-a-folder", None);
        assert!(invalid.effective_root.is_none());
        assert!(!invalid.extensions_allowed);
    }

    #[test]
    fn top_level_listing_and_cache_track_dirs_and_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("target")).unwrap();
        fs::write(dir.path().join("Cargo.toml"), "x").unwrap();
        let listing = read_top_level(dir.path(), TOP_LEVEL_ENTRY_LIMIT);
        assert_eq!(listing.dirs, vec!["target"]);
        assert_eq!(listing.files, vec!["Cargo.toml"]);

        let mut cache = TopLevelCache::new();
        let first = cache.listing(dir.path(), false).clone();
        assert_eq!(first, listing);
        fs::create_dir(dir.path().join("node_modules")).unwrap();
        assert_eq!(cache.listing(dir.path(), false).dirs, vec!["target"]);
        assert_eq!(
            cache.listing(dir.path(), true).dirs,
            vec!["node_modules", "target"]
        );
        let bounded = read_top_level(dir.path(), 1);
        assert_eq!(bounded.dirs.len() + bounded.files.len(), 1);
    }
}

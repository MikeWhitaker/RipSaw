//! VS Code-compatible color themes.
//!
//! Theme discovery only looks in two local folders (next to the executable and
//! under `%LOCALAPPDATA%\RipSaw\themes`). Theme files are parsed once
//! when the catalog is built or refreshed, never per frame. The workbench
//! `colors` map is translated into the app's single [`Palette`] source of
//! truth; `tokenColors` is intentionally ignored for now.
//!
//! Everything that needs filesystem access takes injected directories so the
//! behavior can be unit-tested with temp folders without touching the real
//! user profile.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use eframe::egui::Color32;
use serde_json::Value;

use crate::storage;
use crate::theme::Palette;

/// Human-readable UTF-8 file that remembers the selected appearance.
pub const APPEARANCE_FILE_NAME: &str = "RipSaw.appearance.ini";
/// Pre-rename appearance file, read when no RipSaw file exists yet.
const LEGACY_APPEARANCE_FILE_NAME: &str = "UltimateSearch.appearance.ini";

const THEMES_DIR_NAME: &str = "themes";
const LOCAL_APP_DIR_NAME: &str = storage::APP_DIR_NAME;
const LEGACY_LOCAL_APP_DIR_NAME: &str = storage::LEGACY_APP_DIR_NAME;

/// Popular themes embedded in the executable so they are available without a
/// download. Local files with the same file name override these entries.
/// Licenses and upstream sources are listed in
/// `assets/themes/THIRD_PARTY_NOTICES.md`.
const BUNDLED_THEMES: &[(&str, &str)] = &[
    (
        "Catppuccin-Frappe.json",
        include_str!("../assets/themes/Catppuccin-Frappe.json"),
    ),
    (
        "Catppuccin-Latte.json",
        include_str!("../assets/themes/Catppuccin-Latte.json"),
    ),
    (
        "Catppuccin-Macchiato.json",
        include_str!("../assets/themes/Catppuccin-Macchiato.json"),
    ),
    (
        "Catppuccin-Mocha.json",
        include_str!("../assets/themes/Catppuccin-Mocha.json"),
    ),
    (
        "Dracula.json",
        include_str!("../assets/themes/Dracula.json"),
    ),
    (
        "GitHub-Dark.json",
        include_str!("../assets/themes/GitHub-Dark.json"),
    ),
    (
        "GitHub-Light.json",
        include_str!("../assets/themes/GitHub-Light.json"),
    ),
    (
        "Gruvbox-Dark-Hard.json",
        include_str!("../assets/themes/Gruvbox-Dark-Hard.json"),
    ),
    (
        "Gruvbox-Dark-Medium.json",
        include_str!("../assets/themes/Gruvbox-Dark-Medium.json"),
    ),
    (
        "Gruvbox-Dark-Soft.json",
        include_str!("../assets/themes/Gruvbox-Dark-Soft.json"),
    ),
    (
        "Gruvbox-Light-Hard.json",
        include_str!("../assets/themes/Gruvbox-Light-Hard.json"),
    ),
    (
        "Gruvbox-Light-Medium.json",
        include_str!("../assets/themes/Gruvbox-Light-Medium.json"),
    ),
    (
        "Gruvbox-Light-Soft.json",
        include_str!("../assets/themes/Gruvbox-Light-Soft.json"),
    ),
    ("Nord.json", include_str!("../assets/themes/Nord.json")),
    (
        "OneDarkPro.json",
        include_str!("../assets/themes/OneDarkPro.json"),
    ),
    (
        "TokyoNight-Dark.json",
        include_str!("../assets/themes/TokyoNight-Dark.json"),
    ),
    (
        "TokyoNight-Light.json",
        include_str!("../assets/themes/TokyoNight-Light.json"),
    ),
    (
        "TokyoNight-Storm.json",
        include_str!("../assets/themes/TokyoNight-Storm.json"),
    ),
];

/// Minimum contrast ratio accepted for text derived from theme colors.
/// Stronger values are kept as-is; weaker ones fall back to the built-in
/// palette for that field.
const MIN_TEXT_CONTRAST: f32 = 2.0;

/// The two theme polarities used by the app and by VS Code theme `type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThemeType {
    Dark,
    Light,
}

impl ThemeType {
    fn is_dark(self) -> bool {
        matches!(self, ThemeType::Dark)
    }

    fn label(self) -> &'static str {
        if self.is_dark() {
            "Dark"
        } else {
            "Light"
        }
    }
}

/// Parsed contents of one VS Code color theme file.
#[derive(Clone, Debug, PartialEq)]
struct VscodeTheme {
    name: Option<String>,
    theme_type: ThemeType,
    colors: HashMap<String, Color32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ThemeError;

impl VscodeTheme {
    fn parse(text: &str) -> Result<Self, ThemeError> {
        let text = text.trim_start_matches('\u{feff}');
        let normalized = strip_jsonc(text);
        let root: Value = serde_json::from_str(&normalized).map_err(|_| ThemeError)?;
        let object = root.as_object().ok_or(ThemeError)?;

        let name = object
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(ToOwned::to_owned);

        // Missing, non-object, or empty `colors` maps are all valid partial
        // themes. Invalid individual values are ignored so one bad key cannot
        // discard the whole theme.
        let mut colors = HashMap::new();
        if let Some(Value::Object(map)) = object.get("colors") {
            for (key, value) in map {
                if let Some(hex) = value.as_str() {
                    if let Some(color) = parse_hex_color(hex) {
                        colors.insert(key.clone(), color);
                    }
                }
            }
        }

        let theme_type = object
            .get("type")
            .and_then(Value::as_str)
            .and_then(parse_theme_type)
            .or_else(|| {
                colors
                    .get("editor.background")
                    .map(|color| type_from_background(*color))
            })
            .unwrap_or(ThemeType::Dark);

        Ok(Self {
            name,
            theme_type,
            colors,
        })
    }

    fn palette(&self) -> Palette {
        palette_from_theme(self)
    }

    fn display_name(&self, file_name: &str) -> String {
        if let Some(name) = &self.name {
            return name.clone();
        }
        Path::new(file_name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| file_name.to_owned())
    }
}

/// One parsed theme file that can be selected in Preferences.
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeFile {
    file_name: String,
    display_name: String,
    theme: VscodeTheme,
}

impl ThemeFile {
    /// Build the effective palette for this theme.
    pub fn palette(&self) -> Palette {
        self.theme.palette()
    }
}

/// A persisted appearance choice. File themes are stored by file name only;
/// the discovery folders decide which copy wins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemeSelection {
    System,
    Light,
    Dark,
    File(String),
}

impl ThemeSelection {
    fn from_token(token: &str) -> Option<Self> {
        let token = token.trim();
        if token.eq_ignore_ascii_case("system") {
            return Some(Self::System);
        }
        if token.eq_ignore_ascii_case("light") {
            return Some(Self::Light);
        }
        if token.eq_ignore_ascii_case("dark") {
            return Some(Self::Dark);
        }
        if is_theme_file_name(token) {
            return Some(Self::File(token.to_owned()));
        }
        None
    }

    fn token(&self) -> &str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::File(name) => name,
        }
    }

    fn from_file_contents(text: &str) -> Option<Self> {
        let text = text.trim_start_matches('\u{feff}');
        let mut in_appearance = false;
        let mut theme = None;
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(header) = line
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
            {
                in_appearance = header.trim().eq_ignore_ascii_case("Appearance");
                continue;
            }
            if !in_appearance {
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                if key.trim().eq_ignore_ascii_case("Theme") {
                    theme = Some(value.trim());
                }
            }
        }
        Self::from_token(theme?)
    }

    fn file_contents(&self) -> String {
        format!(
            "# RipSaw appearance (UTF-8)\n[Appearance]\nTheme={}\n",
            self.token()
        )
    }

    /// Load the selection file, falling back to `System` for any unreadable,
    /// corrupt, or unknown content.
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|text| Self::from_file_contents(&text))
            .unwrap_or(Self::System)
    }

    /// Load the current selection file, or the pre-rename file when the current
    /// one does not exist. A present but corrupt current file resolves to
    /// `System` instead of falling back to stale settings.
    fn load_with_fallback(primary: Option<&Path>, legacy: Option<&Path>) -> Self {
        if let Some(path) = primary {
            if fs::metadata(path).is_ok() {
                return Self::load(path);
            }
        }
        legacy.map(Self::load).unwrap_or(Self::System)
    }

    /// Persist atomically, ignoring all I/O errors.
    pub fn save(&self, path: &Path) {
        storage::write_atomic(path, &self.file_contents());
    }
}

/// The catalog entry shown in the Preferences picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeChoice {
    pub selection: ThemeSelection,
    pub label: String,
}

/// Result of resolving the persisted selection against the discovered themes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ResolvedTheme<'a> {
    /// Follow Windows. Also the graceful fallback for a missing/invalid file.
    System,
    BuiltIn {
        dark: bool,
    },
    File(&'a ThemeFile),
}

/// Build the picker entries: the three built-ins followed by every discovered
/// theme file in display-name order.
pub fn theme_choices(themes: &[ThemeFile]) -> Vec<ThemeChoice> {
    let mut choices = vec![
        ThemeChoice {
            selection: ThemeSelection::System,
            label: "System (follow Windows)".to_owned(),
        },
        ThemeChoice {
            selection: ThemeSelection::Light,
            label: "RipSaw Light (Light)".to_owned(),
        },
        ThemeChoice {
            selection: ThemeSelection::Dark,
            label: "RipSaw Dark (Dark)".to_owned(),
        },
    ];
    choices.extend(themes.iter().map(|theme| ThemeChoice {
        selection: ThemeSelection::File(theme.file_name.clone()),
        label: format!(
            "{} ({})",
            theme.display_name,
            theme.theme.theme_type.label()
        ),
    }));
    choices
}

/// Resolve the persisted choice. A file theme that is no longer discovered (or
/// no longer parsed) falls back to `System`.
pub fn resolve_selection<'a>(
    selection: &ThemeSelection,
    themes: &'a [ThemeFile],
) -> ResolvedTheme<'a> {
    match selection {
        ThemeSelection::System => ResolvedTheme::System,
        ThemeSelection::Light => ResolvedTheme::BuiltIn { dark: false },
        ThemeSelection::Dark => ResolvedTheme::BuiltIn { dark: true },
        ThemeSelection::File(file_name) => themes
            .iter()
            .find(|theme| theme.file_name.eq_ignore_ascii_case(file_name))
            .map_or(ResolvedTheme::System, ResolvedTheme::File),
    }
}

/// The production appearance path, using the same writable-directory probe and
/// `%LOCALAPPDATA%` fallback as the suggestion history.
pub fn default_appearance_path() -> Option<PathBuf> {
    storage::default_state_path(APPEARANCE_FILE_NAME)
}

/// Load the selected appearance, falling back to the pre-rename file when the
/// RipSaw file is not present.
pub fn load_default_selection() -> ThemeSelection {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let primary = storage::resolve_state_path(
        APPEARANCE_FILE_NAME,
        exe_dir.as_deref(),
        local_app_data.as_deref(),
    );
    let legacy = storage::resolve_legacy_state_path(
        LEGACY_APPEARANCE_FILE_NAME,
        exe_dir.as_deref(),
        local_app_data.as_deref(),
    );
    ThemeSelection::load_with_fallback(primary.as_deref(), legacy.as_deref())
}

/// Theme folders in precedence order. The legacy per-user folder is included
/// only when it exists, so existing local themes survive the rename.
fn theme_folders(exe_dir: Option<&Path>, local_app_data: Option<&Path>) -> Vec<PathBuf> {
    let mut folders = Vec::new();
    if let Some(exe_dir) = exe_dir {
        folders.push(exe_dir.join(THEMES_DIR_NAME));
    }
    if let Some(local_app_data) = local_app_data {
        folders.push(
            local_app_data
                .join(LOCAL_APP_DIR_NAME)
                .join(THEMES_DIR_NAME),
        );
        let legacy = local_app_data
            .join(LEGACY_LOCAL_APP_DIR_NAME)
            .join(THEMES_DIR_NAME);
        if legacy.is_dir() {
            folders.push(legacy);
        }
    }
    folders
}

fn default_theme_folders() -> Vec<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    theme_folders(exe_dir.as_deref(), local_app_data.as_deref())
}

/// Discover local `.json` themes plus the bundled themes and return the
/// searched folders alongside the parsed catalog. Missing folders and
/// unreadable/invalid files are skipped.
pub fn default_theme_catalog() -> (Vec<PathBuf>, Vec<ThemeFile>) {
    let folders = default_theme_folders();
    let themes = merge_bundled_themes(discover_themes(&folders));
    (folders, themes)
}

fn bundled_themes() -> Vec<ThemeFile> {
    BUNDLED_THEMES
        .iter()
        .filter_map(|(file_name, text)| {
            let theme = VscodeTheme::parse(text).ok()?;
            let display_name = theme.display_name(file_name);
            Some(ThemeFile {
                file_name: (*file_name).to_owned(),
                display_name,
                theme,
            })
        })
        .collect()
}

/// Local files win over a bundled theme with the same file name.
fn merge_bundled_themes(local: Vec<ThemeFile>) -> Vec<ThemeFile> {
    let mut seen: HashSet<String> = local
        .iter()
        .map(|theme| theme.file_name.to_lowercase())
        .collect();
    let mut themes = local;
    for theme in bundled_themes() {
        if seen.insert(theme.file_name.to_lowercase()) {
            themes.push(theme);
        }
    }
    sort_themes(&mut themes);
    themes
}

fn sort_themes(themes: &mut [ThemeFile]) {
    themes.sort_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
            .then_with(|| a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()))
    });
}

fn discover_themes(folders: &[PathBuf]) -> Vec<ThemeFile> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut themes = Vec::new();
    for folder in folders {
        let Ok(entries) = fs::read_dir(folder) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        paths.sort();
        for path in paths {
            if !path.is_file() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !has_json_extension(file_name) {
                continue;
            }
            // Earlier folders win duplicate file names, even if the winning
            // copy turns out to be invalid JSON.
            if !seen.insert(file_name.to_lowercase()) {
                continue;
            }
            if let Some(theme) = load_theme_file(&path) {
                themes.push(theme);
            }
        }
    }
    sort_themes(&mut themes);
    themes
}

fn load_theme_file(path: &Path) -> Option<ThemeFile> {
    let file_name = path.file_name()?.to_str()?.to_owned();
    let text = fs::read_to_string(path).ok()?;
    let theme = VscodeTheme::parse(&text).ok()?;
    let display_name = theme.display_name(&file_name);
    Some(ThemeFile {
        file_name,
        display_name,
        theme,
    })
}

fn has_json_extension(file_name: &str) -> bool {
    Path::new(file_name)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
}

fn is_theme_file_name(name: &str) -> bool {
    !name.is_empty()
        && Path::new(name).file_name().and_then(|part| part.to_str()) == Some(name)
        && !name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        && name.to_ascii_lowercase().ends_with(".json")
}

fn parse_theme_type(value: &str) -> Option<ThemeType> {
    match value.trim().to_ascii_lowercase().as_str() {
        "light" | "hclight" => Some(ThemeType::Light),
        "dark" | "hc" | "hcdark" => Some(ThemeType::Dark),
        _ => None,
    }
}

fn type_from_background(color: Color32) -> ThemeType {
    if relative_luminance(color) > 0.5 {
        ThemeType::Light
    } else {
        ThemeType::Dark
    }
}

/// Remove VS Code's JSONC allowances (line/block comments and trailing
/// commas) so `serde_json` can read real-world theme files. String contents
/// are copied verbatim.
fn strip_jsonc(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut without_comments = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            without_comments.push(ch);
            index += 1;
            while index < chars.len() {
                let inner = chars[index];
                without_comments.push(inner);
                index += 1;
                if inner == '\\' {
                    if index < chars.len() {
                        without_comments.push(chars[index]);
                        index += 1;
                    }
                } else if inner == '"' {
                    break;
                }
            }
        } else if ch == '/' && index + 1 < chars.len() && chars[index + 1] == '/' {
            index += 2;
            while index < chars.len() && chars[index] != '\n' && chars[index] != '\r' {
                index += 1;
            }
            without_comments.push(' ');
        } else if ch == '/' && index + 1 < chars.len() && chars[index + 1] == '*' {
            index += 2;
            while index + 1 < chars.len() && !(chars[index] == '*' && chars[index + 1] == '/') {
                index += 1;
            }
            if index + 1 < chars.len() {
                index += 2;
            } else {
                index = chars.len();
            }
            without_comments.push(' ');
        } else {
            without_comments.push(ch);
            index += 1;
        }
    }

    let chars: Vec<char> = without_comments.chars().collect();
    let mut out = String::with_capacity(without_comments.len());
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '"' {
            out.push(ch);
            index += 1;
            while index < chars.len() {
                let inner = chars[index];
                out.push(inner);
                index += 1;
                if inner == '\\' {
                    if index < chars.len() {
                        out.push(chars[index]);
                        index += 1;
                    }
                } else if inner == '"' {
                    break;
                }
            }
            continue;
        }
        if ch == ',' {
            let mut next = index + 1;
            while next < chars.len() && chars[next].is_whitespace() {
                next += 1;
            }
            if next < chars.len() && (chars[next] == '}' || chars[next] == ']') {
                index += 1;
                continue;
            }
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// Parse `#RGB`, `#RGBA`, `#RRGGBB`, and `#RRGGBBAA` (case-insensitive).
fn parse_hex_color(text: &str) -> Option<Color32> {
    let hex = text.trim().strip_prefix('#')?.as_bytes();
    let digit = |byte: u8| -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    };
    let pair = |high: u8, low: u8| -> Option<u8> { Some(digit(high)? * 16 + digit(low)?) };
    match hex.len() {
        3 => {
            let r = digit(hex[0])? * 17;
            let g = digit(hex[1])? * 17;
            let b = digit(hex[2])? * 17;
            Some(Color32::from_rgb(r, g, b))
        }
        4 => {
            let r = digit(hex[0])? * 17;
            let g = digit(hex[1])? * 17;
            let b = digit(hex[2])? * 17;
            let a = digit(hex[3])? * 17;
            Some(Color32::from_rgba_unmultiplied(r, g, b, a))
        }
        6 => {
            let r = pair(hex[0], hex[1])?;
            let g = pair(hex[2], hex[3])?;
            let b = pair(hex[4], hex[5])?;
            Some(Color32::from_rgb(r, g, b))
        }
        8 => {
            let r = pair(hex[0], hex[1])?;
            let g = pair(hex[2], hex[3])?;
            let b = pair(hex[4], hex[5])?;
            let a = pair(hex[6], hex[7])?;
            Some(Color32::from_rgba_unmultiplied(r, g, b, a))
        }
        _ => None,
    }
}

/// Convert the workbench colors of a parsed theme into the app palette.
///
/// The built-in palette for the resolved light/dark polarity is the starting
/// point. Mapped VS Code keys are overlaid, dependent fields are derived, and
/// values that would make text unreadable fall back to the built-in palette.
fn palette_from_theme(theme: &VscodeTheme) -> Palette {
    let base = Palette::for_dark(theme.theme_type.is_dark());
    if theme.colors.is_empty() {
        return base;
    }
    let dark = theme.theme_type.is_dark();
    let colors = &theme.colors;
    let get = |key: &str| colors.get(key).copied();

    // Surfaces.
    let app_bg = get("editor.background")
        .map(|color| flatten(color, base.app_bg))
        .unwrap_or(base.app_bg);
    let panel_bg = match get("sideBar.background") {
        Some(color) => flatten(color, app_bg),
        None if get("editor.background").is_some() => derive_panel(app_bg, dark),
        None => base.panel_bg,
    };
    let field_bg = match get("input.background") {
        Some(color) => flatten(color, panel_bg),
        None if app_bg != base.app_bg || panel_bg != base.panel_bg => derive_field(panel_bg, dark),
        None => base.field_bg,
    };
    let list_hover = get("list.hoverBackground");
    let selection_direct = get("list.activeSelectionBackground");

    // Text.
    let foreground_source = get("foreground").or_else(|| get("editor.foreground"));
    let foreground = foreground_source.map(|color| flatten(color, app_bg));
    let usable_foreground = foreground.filter(|color| {
        readable(*color, app_bg) && readable(*color, panel_bg) && readable(*color, field_bg)
    });
    let text = usable_foreground.unwrap_or(base.text);
    let text_strong = usable_foreground.unwrap_or(base.text_strong);
    let muted = match get("descriptionForeground") {
        Some(color) => {
            let color = flatten(color, app_bg);
            if readable(color, app_bg) && readable(color, panel_bg) && readable(color, field_bg) {
                color
            } else {
                base.muted
            }
        }
        None => match usable_foreground {
            Some(foreground) => {
                let derived = mix(foreground, app_bg, 0.7);
                if readable(derived, app_bg)
                    && readable(derived, panel_bg)
                    && readable(derived, field_bg)
                {
                    derived
                } else {
                    base.muted
                }
            }
            None => base.muted,
        },
    };
    let disabled_text = match get("disabledForeground") {
        Some(color) => {
            let color = flatten(color, app_bg);
            if readable(color, app_bg) && readable(color, panel_bg) {
                color
            } else {
                base.disabled_text
            }
        }
        None => base.disabled_text,
    };
    let field_hover_bg = match list_hover {
        Some(color) => {
            let color = flatten(color, field_bg);
            if readable(text, color) && readable(muted, color) {
                color
            } else if readable(text, base.field_hover_bg) && readable(muted, base.field_hover_bg) {
                base.field_hover_bg
            } else {
                derive_hover(field_bg, dark)
            }
        }
        None if field_bg != base.field_bg => {
            let derived = derive_hover(field_bg, dark);
            if readable(text, derived) && readable(muted, derived) {
                derived
            } else {
                base.field_hover_bg
            }
        }
        None => base.field_hover_bg,
    };

    // Borders.
    let border_direct = get("input.border")
        .or_else(|| get("panel.border"))
        .or_else(|| get("contrastBorder"));
    let border = match border_direct {
        Some(color) => flatten(color, panel_bg),
        None => base.border,
    };
    let border_strong = match get("contrastBorder") {
        Some(color) => flatten(color, panel_bg),
        None => match border_direct {
            Some(color) => mix(flatten(color, panel_bg), text, 0.3),
            None => base.border_strong,
        },
    };

    // Accent family.
    let accent_source = get("button.background")
        .or_else(|| get("focusBorder"))
        .or_else(|| get("textLink.foreground"));
    let accent = match accent_source {
        Some(color) => {
            let color = flatten(color, panel_bg);
            if readable(color, panel_bg) && readable(color, app_bg) {
                color
            } else {
                base.accent
            }
        }
        None => base.accent,
    };
    let accent_changed = accent != base.accent;
    let accent_hover = match get("button.hoverBackground") {
        Some(color) => {
            let color = flatten(color, panel_bg);
            if readable(color, panel_bg) {
                color
            } else if accent_changed {
                derive_accent_hover(accent, dark)
            } else {
                base.accent_hover
            }
        }
        None if accent_changed => derive_accent_hover(accent, dark),
        None => base.accent_hover,
    };
    let accent_pressed = if accent_changed || accent_hover != base.accent_hover {
        derive_accent_pressed(accent_hover)
    } else {
        base.accent_pressed
    };
    let on_accent = match get("button.foreground") {
        Some(color) => {
            let color = flatten(color, accent);
            if readable(color, accent) {
                color
            } else {
                best_contrast(accent, base.on_accent)
            }
        }
        None if accent_changed => best_contrast(accent, base.on_accent),
        None => base.on_accent,
    };
    let soft_derived = mix(accent, panel_bg, 0.2);
    let accent_soft_candidate = selection_direct
        .or(list_hover)
        .map(|color| flatten(color, panel_bg))
        .unwrap_or_else(|| {
            if accent_changed || panel_bg != base.panel_bg {
                soft_derived
            } else {
                base.accent_soft
            }
        });
    let accent_soft = [accent_soft_candidate, soft_derived, base.accent_soft]
        .into_iter()
        .find(|color| readable(accent, *color) && readable(text, *color))
        .unwrap_or(base.accent_soft);
    let accent_soft_hover = match list_hover {
        Some(color) => {
            let color = flatten(color, panel_bg);
            if readable(accent, color) && readable(text, color) {
                color
            } else {
                accent_soft_hover_from(accent_soft, accent, panel_bg, text, base.accent_soft_hover)
            }
        }
        None if accent_soft != base.accent_soft || accent_changed => {
            accent_soft_hover_from(accent_soft, accent, panel_bg, text, base.accent_soft_hover)
        }
        None => base.accent_soft_hover,
    };
    let focus_ring = match get("focusBorder") {
        Some(color) => {
            let color = flatten(color, panel_bg);
            if readable(color, panel_bg) {
                color
            } else {
                accent
            }
        }
        None => accent,
    };

    // Row backgrounds.
    let hover_bg = match list_hover {
        Some(color) => {
            let color = flatten(color, app_bg);
            if readable(text, color) && readable(muted, color) {
                color
            } else if readable(text, base.hover_bg) && readable(muted, base.hover_bg) {
                base.hover_bg
            } else {
                accent_soft
            }
        }
        None => {
            let candidate = if app_bg != base.app_bg || panel_bg != base.panel_bg {
                derive_hover(panel_bg, dark)
            } else {
                base.hover_bg
            };
            if readable(text, candidate) && readable(muted, candidate) {
                candidate
            } else {
                base.hover_bg
            }
        }
    };
    let selected_bg = match selection_direct {
        Some(color) => {
            let color = flatten(color, app_bg);
            if readable(text, color) && readable(muted, color) {
                color
            } else if readable(text, base.selected_bg) && readable(muted, base.selected_bg) {
                base.selected_bg
            } else {
                accent_soft
            }
        }
        None => accent_soft,
    };

    // Match highlighting.
    let match_bg = match get("editor.findMatchBackground") {
        Some(color) => flatten(color, app_bg),
        None if accent_changed => mix(accent, app_bg, 0.35),
        None => base.match_bg,
    };
    let match_fg = match get("editor.findMatchForeground").or_else(|| get("button.foreground")) {
        Some(color) => {
            let color = flatten(color, match_bg);
            if readable(color, match_bg) {
                color
            } else {
                best_contrast(match_bg, base.match_fg)
            }
        }
        None => {
            if readable(base.match_fg, match_bg) {
                base.match_fg
            } else {
                best_contrast(match_bg, base.match_fg)
            }
        }
    };

    // Callouts.
    let danger = match get("errorForeground") {
        Some(color) => {
            let color = flatten(color, app_bg);
            if readable(color, app_bg) && readable(color, panel_bg) {
                color
            } else {
                base.danger
            }
        }
        None => base.danger,
    };
    let danger_bg = match get("inputValidation.errorBackground") {
        Some(color) => readable_candidate(
            flatten(color, app_bg),
            danger,
            &[base.danger_bg, mix(danger, app_bg, 0.2)],
            base.danger_bg,
        ),
        None => base.danger_bg,
    };
    let warning = match get("editorWarning.foreground") {
        Some(color) => {
            let color = flatten(color, app_bg);
            if readable(color, app_bg) && readable(color, panel_bg) {
                color
            } else {
                base.warning
            }
        }
        None => base.warning,
    };
    let warning_bg = match get("inputValidation.warningBackground") {
        Some(color) => readable_candidate(
            flatten(color, app_bg),
            warning,
            &[base.warning_bg, mix(warning, app_bg, 0.2)],
            base.warning_bg,
        ),
        None => base.warning_bg,
    };
    let notice_bg = match get("notifications.infoBackground") {
        Some(color) => readable_candidate(
            flatten(color, app_bg),
            text,
            &[base.notice_bg, accent_soft],
            base.notice_bg,
        ),
        None => accent_soft,
    };

    // Headers, line numbers, and gutters.
    let header_file = usable_foreground.unwrap_or(base.header_file);
    let header_dir = header_text(
        get("descriptionForeground").or_else(|| get("editorLineNumber.foreground")),
        app_bg,
        panel_bg,
        base.header_dir,
    );
    let context_text = header_text(
        get("descriptionForeground").or_else(|| get("editorCodeLens.foreground")),
        app_bg,
        panel_bg,
        base.context_text,
    );
    let gutter = header_text(
        get("editorLineNumber.foreground").or_else(|| get("descriptionForeground")),
        app_bg,
        panel_bg,
        base.gutter,
    );
    let gap = header_text(
        get("editorCodeLens.foreground").or_else(|| get("editorLineNumber.foreground")),
        app_bg,
        panel_bg,
        base.gap,
    );

    // Buttons.
    let button_bg = match get("button.secondaryBackground") {
        Some(color) => flatten(color, panel_bg),
        None if panel_bg != base.panel_bg => derive_field(panel_bg, dark),
        None => base.button_bg,
    };
    let button_hover = match get("button.secondaryHoverBackground") {
        Some(color) => flatten(color, panel_bg),
        None if button_bg != base.button_bg => derive_hover(button_bg, dark),
        None => base.button_hover,
    };
    let button_active = if button_bg != base.button_bg || button_hover != base.button_hover {
        derive_pressed(button_hover, dark)
    } else {
        base.button_active
    };
    let button_border = match get("button.border")
        .or_else(|| get("input.border"))
        .or_else(|| get("panel.border"))
        .or_else(|| get("contrastBorder"))
    {
        Some(color) => flatten(color, panel_bg),
        None if button_bg != base.button_bg => border,
        None => base.button_border,
    };
    let disabled_bg = if disabled_text != base.disabled_text || panel_bg != base.panel_bg {
        let derived = mix(disabled_text, panel_bg, 0.12);
        if readable(disabled_text, derived) {
            derived
        } else {
            base.disabled_bg
        }
    } else {
        base.disabled_bg
    };

    Palette {
        dark,
        app_bg,
        panel_bg,
        field_bg,
        field_hover_bg,
        text,
        text_strong,
        muted,
        disabled_text,
        border,
        border_strong,
        accent,
        accent_hover,
        accent_pressed,
        on_accent,
        accent_soft,
        accent_soft_hover,
        focus_ring,
        hover_bg,
        selected_bg,
        match_bg,
        match_fg,
        danger,
        danger_bg,
        warning,
        warning_bg,
        notice_bg,
        header_file,
        header_dir,
        context_text,
        gutter,
        gap,
        button_bg,
        button_hover,
        button_active,
        button_border,
        disabled_bg,
        file_types: base.file_types,
    }
}

fn accent_soft_hover_from(
    accent_soft: Color32,
    accent: Color32,
    panel_bg: Color32,
    text: Color32,
    base_hover: Color32,
) -> Color32 {
    let derived = mix(accent, panel_bg, 0.28);
    let towards_accent = mix(accent_soft, accent, 0.25);
    [derived, towards_accent, base_hover]
        .into_iter()
        .find(|color| readable(accent, *color) && readable(text, *color) && *color != accent_soft)
        .unwrap_or(base_hover)
}

fn readable_candidate(
    candidate: Color32,
    foreground: Color32,
    fallbacks: &[Color32],
    base: Color32,
) -> Color32 {
    if readable(foreground, candidate) {
        return candidate;
    }
    fallbacks
        .iter()
        .copied()
        .find(|color| readable(foreground, *color))
        .unwrap_or(base)
}

fn header_text(
    source: Option<Color32>,
    app_bg: Color32,
    panel_bg: Color32,
    base: Color32,
) -> Color32 {
    match source {
        Some(color) => {
            let color = flatten(color, app_bg);
            if readable(color, app_bg) && readable(color, panel_bg) {
                color
            } else {
                base
            }
        }
        None => base,
    }
}

fn derive_panel(app_bg: Color32, dark: bool) -> Color32 {
    if dark {
        lighten(app_bg, 0.06)
    } else {
        darken(app_bg, 0.025)
    }
}

fn derive_field(panel_bg: Color32, dark: bool) -> Color32 {
    if dark {
        lighten(panel_bg, 0.05)
    } else {
        mix(Color32::WHITE, panel_bg, 0.45)
    }
}

fn derive_hover(surface: Color32, dark: bool) -> Color32 {
    if dark {
        lighten(surface, 0.06)
    } else {
        darken(surface, 0.035)
    }
}

fn derive_pressed(surface: Color32, dark: bool) -> Color32 {
    if dark {
        lighten(surface, 0.05)
    } else {
        darken(surface, 0.05)
    }
}

fn derive_accent_hover(accent: Color32, dark: bool) -> Color32 {
    if dark {
        lighten(accent, 0.12)
    } else {
        darken(accent, 0.09)
    }
}

fn derive_accent_pressed(accent_hover: Color32) -> Color32 {
    darken(accent_hover, 0.12)
}

fn lighten(color: Color32, amount: f32) -> Color32 {
    mix(Color32::WHITE, color, amount)
}

fn darken(color: Color32, amount: f32) -> Color32 {
    mix(Color32::BLACK, color, amount)
}

fn mix(a: Color32, b: Color32, weight_a: f32) -> Color32 {
    let weight = weight_a.clamp(0.0, 1.0);
    let b = flatten(b, Color32::BLACK);
    let a = flatten(a, b);
    let [ar, ag, ab, _] = a.to_srgba_unmultiplied();
    let [br, bg, bb, _] = b.to_srgba_unmultiplied();
    let lerp = |x: u8, y: u8| -> u8 {
        (x as f32 * weight + y as f32 * (1.0 - weight))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgb(lerp(ar, br), lerp(ag, bg), lerp(ab, bb))
}

/// Composite an alpha-bearing color over an opaque background.
fn flatten(color: Color32, background: Color32) -> Color32 {
    let [r, g, b, alpha] = color.to_srgba_unmultiplied();
    if alpha == 255 {
        return Color32::from_rgb(r, g, b);
    }
    if alpha == 0 {
        return background;
    }
    let [br, bg, bb, _] = background.to_srgba_unmultiplied();
    let alpha = alpha as u32;
    let inverse = 255 - alpha;
    let blend = |channel: u8, back: u8| -> u8 {
        ((channel as u32 * alpha + back as u32 * inverse) / 255) as u8
    };
    Color32::from_rgb(blend(r, br), blend(g, bg), blend(b, bb))
}

fn relative_luminance(color: Color32) -> f32 {
    let [r, g, b, _] = color.to_srgba_unmultiplied();
    let channel = |value: u8| -> f32 {
        let value = value as f32 / 255.0;
        if value <= 0.040_45 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

fn contrast_ratio(a: Color32, b: Color32) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (lighter, darker) = if la >= lb { (la, lb) } else { (lb, la) };
    (lighter + 0.05) / (darker + 0.05)
}

fn readable(foreground: Color32, background: Color32) -> bool {
    let foreground = flatten(foreground, background);
    let background = flatten(background, Color32::BLACK);
    contrast_ratio(foreground, background) >= MIN_TEXT_CONTRAST
}

fn best_contrast(background: Color32, fallback: Color32) -> Color32 {
    let white = contrast_ratio(Color32::WHITE, background);
    let black = contrast_ratio(Color32::BLACK, background);
    let (color, ratio) = if white >= black {
        (Color32::WHITE, white)
    } else {
        (Color32::BLACK, black)
    };
    if ratio >= MIN_TEXT_CONTRAST {
        color
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgb(r: u8, g: u8, b: u8) -> Color32 {
        Color32::from_rgb(r, g, b)
    }

    fn theme_json(name: &str, theme_type: Option<&str>, colors: &[(&str, &str)]) -> String {
        let mut colors_map = serde_json::Map::new();
        for (key, value) in colors {
            colors_map.insert((*key).to_owned(), Value::String((*value).to_owned()));
        }
        let mut root = serde_json::Map::new();
        root.insert("name".to_owned(), Value::String(name.to_owned()));
        if let Some(theme_type) = theme_type {
            root.insert("type".to_owned(), Value::String(theme_type.to_owned()));
        }
        root.insert("colors".to_owned(), Value::Object(colors_map));
        Value::Object(root).to_string()
    }

    #[test]
    fn hex_colors_parse_three_four_six_and_eight_digits_case_insensitively() {
        assert_eq!(parse_hex_color("#abc"), Some(rgb(0xaa, 0xbb, 0xcc)));
        assert_eq!(parse_hex_color("#ABC"), Some(rgb(0xaa, 0xbb, 0xcc)));
        assert_eq!(
            parse_hex_color("#abcd"),
            Some(Color32::from_rgba_unmultiplied(0xaa, 0xbb, 0xcc, 0xdd))
        );
        assert_eq!(
            parse_hex_color("#ABCD"),
            Some(Color32::from_rgba_unmultiplied(0xaa, 0xbb, 0xcc, 0xdd))
        );
        assert_eq!(parse_hex_color("#112233"), Some(rgb(0x11, 0x22, 0x33)));
        assert_eq!(parse_hex_color("#aBcDeF"), Some(rgb(0xab, 0xcd, 0xef)));
        assert_eq!(
            parse_hex_color("#11223344"),
            Some(Color32::from_rgba_unmultiplied(0x11, 0x22, 0x33, 0x44))
        );
        assert_eq!(parse_hex_color("  #112233  "), Some(rgb(0x11, 0x22, 0x33)));
        for invalid in [
            "",
            "#",
            "#1",
            "#12",
            "#12345",
            "#1234567",
            "#123456789",
            "#ggg",
            "#12345g",
            "112233",
        ] {
            assert_eq!(
                parse_hex_color(invalid),
                None,
                "{invalid} should be invalid"
            );
        }
    }

    #[test]
    fn representative_workbench_keys_map_into_palette_fields() {
        let json = theme_json(
            "Mapped",
            Some("dark"),
            &[
                ("editor.background", "#101418"),
                ("sideBar.background", "#181c20"),
                ("input.background", "#20262c"),
                ("foreground", "#e6edf3"),
                ("descriptionForeground", "#9aa4ae"),
                ("disabledForeground", "#6b7280"),
                ("input.border", "#30363d"),
                ("button.background", "#2f81f7"),
                ("button.hoverBackground", "#388bfd"),
                ("button.foreground", "#ffffff"),
                ("list.activeSelectionBackground", "#1f3a5f"),
                ("list.hoverBackground", "#27303a"),
                ("focusBorder", "#58a6ff"),
                ("editor.findMatchBackground", "#9e6a03"),
                ("editor.findMatchForeground", "#ffffff"),
                ("errorForeground", "#ff7b72"),
                ("inputValidation.errorBackground", "#3d1418"),
                ("editorWarning.foreground", "#d29922"),
                ("inputValidation.warningBackground", "#3d2f12"),
                ("notifications.infoBackground", "#1c2f45"),
                ("editorLineNumber.foreground", "#6e7681"),
                ("editorCodeLens.foreground", "#8b949e"),
                ("button.secondaryBackground", "#21262d"),
                ("button.secondaryHoverBackground", "#30363d"),
            ],
        );
        let theme = VscodeTheme::parse(&json).unwrap();
        let palette = theme.palette();

        assert!(palette.dark);
        assert_eq!(palette.app_bg, rgb(0x10, 0x14, 0x18));
        assert_eq!(palette.panel_bg, rgb(0x18, 0x1c, 0x20));
        assert_eq!(palette.field_bg, rgb(0x20, 0x26, 0x2c));
        assert_eq!(palette.field_hover_bg, rgb(0x27, 0x30, 0x3a));
        assert_eq!(palette.text, rgb(0xe6, 0xed, 0xf3));
        assert_eq!(palette.text_strong, rgb(0xe6, 0xed, 0xf3));
        assert_eq!(palette.muted, rgb(0x9a, 0xa4, 0xae));
        assert_eq!(palette.disabled_text, rgb(0x6b, 0x72, 0x80));
        assert_eq!(palette.border, rgb(0x30, 0x36, 0x3d));
        assert_eq!(
            palette.border_strong,
            mix(rgb(0x30, 0x36, 0x3d), palette.text, 0.3)
        );
        assert_eq!(palette.accent, rgb(0x2f, 0x81, 0xf7));
        assert_eq!(palette.accent_hover, rgb(0x38, 0x8b, 0xfd));
        assert_eq!(palette.on_accent, rgb(0xff, 0xff, 0xff));
        assert_eq!(palette.accent_soft, rgb(0x1f, 0x3a, 0x5f));
        assert_eq!(palette.accent_soft_hover, rgb(0x27, 0x30, 0x3a));
        assert_eq!(palette.focus_ring, rgb(0x58, 0xa6, 0xff));
        assert_eq!(palette.hover_bg, rgb(0x27, 0x30, 0x3a));
        assert_eq!(palette.selected_bg, rgb(0x1f, 0x3a, 0x5f));
        assert_eq!(palette.match_bg, rgb(0x9e, 0x6a, 0x03));
        assert_eq!(palette.match_fg, rgb(0xff, 0xff, 0xff));
        assert_eq!(palette.danger, rgb(0xff, 0x7b, 0x72));
        assert_eq!(palette.danger_bg, rgb(0x3d, 0x14, 0x18));
        assert_eq!(palette.warning, rgb(0xd2, 0x99, 0x22));
        assert_eq!(palette.warning_bg, rgb(0x3d, 0x2f, 0x12));
        assert_eq!(palette.notice_bg, rgb(0x1c, 0x2f, 0x45));
        assert_eq!(palette.header_file, rgb(0xe6, 0xed, 0xf3));
        assert_eq!(palette.header_dir, rgb(0x9a, 0xa4, 0xae));
        assert_eq!(palette.context_text, rgb(0x9a, 0xa4, 0xae));
        assert_eq!(palette.gutter, rgb(0x6e, 0x76, 0x81));
        assert_eq!(palette.gap, rgb(0x8b, 0x94, 0x9e));
        assert_eq!(palette.button_bg, rgb(0x21, 0x26, 0x2d));
        assert_eq!(palette.button_hover, rgb(0x30, 0x36, 0x3d));
        assert_eq!(
            palette.button_active,
            derive_pressed(rgb(0x30, 0x36, 0x3d), true)
        );
        assert_eq!(palette.button_border, rgb(0x30, 0x36, 0x3d));
        assert_eq!(
            palette.disabled_bg,
            mix(rgb(0x6b, 0x72, 0x80), rgb(0x18, 0x1c, 0x20), 0.12)
        );
    }

    #[test]
    fn partial_theme_derives_from_editor_background_and_detects_type() {
        let base_dark = Palette::for_dark(true);
        let base_light = Palette::for_dark(false);

        let dark = VscodeTheme::parse(r##"{"colors":{"editor.background":"#1e1e1e"}}"##).unwrap();
        assert_eq!(dark.theme_type, ThemeType::Dark);
        let palette = dark.palette();
        assert!(palette.dark);
        assert_eq!(palette.app_bg, rgb(0x1e, 0x1e, 0x1e));
        assert_eq!(palette.panel_bg, derive_panel(rgb(0x1e, 0x1e, 0x1e), true));
        assert_eq!(palette.text, base_dark.text);
        assert_eq!(palette.accent, base_dark.accent);

        let light = VscodeTheme::parse(r##"{"colors":{"editor.background":"#fafafa"}}"##).unwrap();
        assert_eq!(light.theme_type, ThemeType::Light);
        let palette = light.palette();
        assert!(!palette.dark);
        assert_eq!(palette.app_bg, rgb(0xfa, 0xfa, 0xfa));
        assert_eq!(palette.panel_bg, derive_panel(rgb(0xfa, 0xfa, 0xfa), false));
        assert_eq!(palette.text, base_light.text);

        // An explicit type wins over the background luminance.
        let explicit =
            VscodeTheme::parse(r##"{"type":"light","colors":{"editor.background":"#000000"}}"##)
                .unwrap();
        assert_eq!(explicit.theme_type, ThemeType::Light);
        assert!(!explicit.palette().dark);
    }

    #[test]
    fn invalid_json_missing_colors_invalid_values_and_missing_type_are_handled() {
        assert!(VscodeTheme::parse("{ not json").is_err());
        assert!(VscodeTheme::parse("[]").is_err());
        assert!(VscodeTheme::parse("null").is_err());

        let no_colors = VscodeTheme::parse(r#"{"name":"No Colors"}"#).unwrap();
        assert_eq!(no_colors.theme_type, ThemeType::Dark);
        assert_eq!(no_colors.palette(), Palette::for_dark(true));

        // Some Windows editors write a UTF-8 BOM; it must not hide a valid theme.
        let with_bom =
            VscodeTheme::parse("\u{feff}{\"name\":\"BOM\",\"type\":\"dark\",\"colors\":{}}")
                .unwrap();
        assert_eq!(with_bom.name.as_deref(), Some("BOM"));

        // VS Code theme files are JSONC in practice: comments and trailing
        // commas are accepted, but comment-like text inside strings is not
        // touched.
        let jsonc = VscodeTheme::parse(
            r##"{
                // line comment
                "name": "JSONC // not a comment",
                "type": "dark", /* block comment */
                "colors": {
                    "editor.background": "#101010", // another comment
                    "foreground": "#ffffff",
                },
            }"##,
        )
        .unwrap();
        assert_eq!(jsonc.name.as_deref(), Some("JSONC // not a comment"));
        assert_eq!(jsonc.palette().app_bg, rgb(0x10, 0x10, 0x10));
        assert_eq!(jsonc.palette().text, rgb(0xff, 0xff, 0xff));

        let partial = VscodeTheme::parse(
            r##"{
                "name": "Partial",
                "colors": {
                    "editor.background": "#123456",
                    "foreground": "not-a-color",
                    "sideBar.background": 123,
                    "button.background": "#zzzzzz",
                    "input.background": "#abc"
                }
            }"##,
        )
        .unwrap();
        assert_eq!(partial.theme_type, ThemeType::Dark);
        let palette = partial.palette();
        assert_eq!(palette.app_bg, rgb(0x12, 0x34, 0x56));
        assert_eq!(palette.panel_bg, derive_panel(rgb(0x12, 0x34, 0x56), true));
        assert_eq!(palette.field_bg, rgb(0xaa, 0xbb, 0xcc));
        assert_eq!(palette.text, Palette::for_dark(true).text);
        assert_eq!(palette.accent, Palette::for_dark(true).accent);
    }

    #[test]
    fn unreadable_theme_text_falls_back_to_the_built_in_palette() {
        let base = Palette::for_dark(true);
        let theme = VscodeTheme::parse(
            r##"{
                "type": "dark",
                "colors": {
                    "editor.background": "#111111",
                    "sideBar.background": "#111111",
                    "foreground": "#111111",
                    "descriptionForeground": "#121212",
                    "accent": "#111111",
                    "button.background": "#111111",
                    "list.activeSelectionBackground": "#111111"
                }
            }"##,
        )
        .unwrap();
        let palette = theme.palette();
        assert_eq!(palette.text, base.text);
        assert_eq!(palette.text_strong, base.text_strong);
        assert_eq!(palette.muted, base.muted);
        assert_eq!(palette.accent, base.accent);
        assert!(readable(palette.accent, palette.accent_soft));
        assert!(readable(palette.text, palette.accent_soft));
    }

    #[test]
    fn discovery_prefers_the_exe_folder_and_skips_missing_folders_and_duplicates() {
        let exe = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let exe_themes = exe.path().join("themes");
        let local_themes = local.path().join("RipSaw").join("themes");
        fs::create_dir_all(&exe_themes).unwrap();
        fs::create_dir_all(&local_themes).unwrap();

        fs::write(
            exe_themes.join("Shared.json"),
            r#"{"name":"Exe Shared","type":"dark","colors":{}}"#,
        )
        .unwrap();
        fs::write(
            local_themes.join("Shared.json"),
            r#"{"name":"Local Shared","type":"dark","colors":{}}"#,
        )
        .unwrap();
        fs::write(
            local_themes.join("LocalOnly.json"),
            r#"{"name":"Local Only","type":"light","colors":{}}"#,
        )
        .unwrap();
        fs::write(exe_themes.join("Broken.json"), "{oops").unwrap();
        fs::write(exe_themes.join("Notes.txt"), "ignored").unwrap();
        fs::write(
            exe_themes.join("NoName.json"),
            r##"{"type":"dark","colors":{"editor.background":"#111111"}}"##,
        )
        .unwrap();

        let folders = theme_folders(Some(exe.path()), Some(local.path()));
        assert_eq!(folders, vec![exe_themes.clone(), local_themes.clone()]);
        let themes = discover_themes(&folders);
        assert_eq!(themes.len(), 3);

        let shared = themes
            .iter()
            .find(|theme| theme.file_name == "Shared.json")
            .unwrap();
        assert_eq!(shared.display_name, "Exe Shared");
        let local_only = themes
            .iter()
            .find(|theme| theme.file_name == "LocalOnly.json")
            .unwrap();
        assert_eq!(local_only.display_name, "Local Only");
        let no_name = themes
            .iter()
            .find(|theme| theme.file_name == "NoName.json")
            .unwrap();
        assert_eq!(no_name.display_name, "NoName");
        assert!(!themes.iter().any(|theme| theme.file_name == "Broken.json"));

        let missing = discover_themes(&[
            exe.path().join("absent"),
            local.path().join("RipSaw").join("absent"),
        ]);
        assert!(missing.is_empty());
    }

    #[test]
    fn bundled_themes_are_available_and_usable() {
        let themes = bundled_themes();
        for expected in [
            "OneDarkPro.json",
            "Dracula.json",
            "Nord.json",
            "GitHub-Light.json",
            "GitHub-Dark.json",
            "Catppuccin-Latte.json",
            "Catppuccin-Frappe.json",
            "Catppuccin-Macchiato.json",
            "Catppuccin-Mocha.json",
            "TokyoNight-Dark.json",
            "TokyoNight-Storm.json",
            "TokyoNight-Light.json",
            "Gruvbox-Dark-Hard.json",
            "Gruvbox-Dark-Medium.json",
            "Gruvbox-Dark-Soft.json",
            "Gruvbox-Light-Hard.json",
            "Gruvbox-Light-Medium.json",
            "Gruvbox-Light-Soft.json",
        ] {
            assert!(
                themes.iter().any(|theme| theme.file_name == expected),
                "missing bundled theme {expected}"
            );
        }

        for (name, expected_type) in [
            ("One Dark Pro", ThemeType::Dark),
            ("Dracula", ThemeType::Dark),
            ("Nord", ThemeType::Dark),
            ("GitHub Light", ThemeType::Light),
            ("GitHub Dark", ThemeType::Dark),
            ("Catppuccin Latte", ThemeType::Light),
            ("Catppuccin Mocha", ThemeType::Dark),
            ("Tokyo Night", ThemeType::Dark),
            ("Tokyo Night Storm", ThemeType::Dark),
            ("Tokyo Night Light", ThemeType::Light),
            ("Gruvbox Dark Medium", ThemeType::Dark),
            ("Gruvbox Light Medium", ThemeType::Light),
        ] {
            let theme = themes
                .iter()
                .find(|theme| theme.display_name == name)
                .unwrap_or_else(|| panic!("missing bundled theme {name}"));
            assert_eq!(
                theme.theme.theme_type, expected_type,
                "wrong type for {name}"
            );
        }

        match resolve_selection(
            &ThemeSelection::File("Catppuccin-Latte.json".to_owned()),
            &themes,
        ) {
            ResolvedTheme::File(file) => assert!(!file.palette().dark),
            other => panic!("bundled file selection should resolve, got {other:?}"),
        }

        for theme in &themes {
            let palette = theme.palette();
            let name = &theme.display_name;
            assert!(
                readable(palette.text, palette.app_bg),
                "{name}: text on app background"
            );
            assert!(
                readable(palette.text, palette.panel_bg),
                "{name}: text on panel background"
            );
            assert!(
                readable(palette.muted, palette.app_bg),
                "{name}: muted text on app background"
            );
            assert!(
                readable(palette.text, palette.selected_bg),
                "{name}: text on selected row"
            );
            assert!(
                readable(palette.accent, palette.accent_soft),
                "{name}: accent on soft selection"
            );
            assert!(
                readable(palette.on_accent, palette.accent),
                "{name}: on-accent text"
            );
            assert!(
                readable(palette.match_fg, palette.match_bg),
                "{name}: match highlight text"
            );
        }
    }

    #[test]
    fn local_theme_overrides_a_bundled_theme_with_the_same_file_name() {
        let local_theme = VscodeTheme::parse(
            r##"{"name":"Local Override","type":"light","colors":{"editor.background":"#ffffff"}}"##,
        )
        .unwrap();
        let local = vec![ThemeFile {
            file_name: "OneDarkPro.json".to_owned(),
            display_name: local_theme.display_name("OneDarkPro.json"),
            theme: local_theme,
        }];
        let merged = merge_bundled_themes(local);
        let one_dark = merged
            .iter()
            .find(|theme| theme.file_name == "OneDarkPro.json")
            .unwrap();
        assert_eq!(one_dark.display_name, "Local Override");
        assert!(!one_dark.palette().dark);
        assert_eq!(
            merged
                .iter()
                .filter(|theme| theme.file_name == "OneDarkPro.json")
                .count(),
            1
        );
        assert!(merged.iter().any(|theme| theme.file_name == "Nord.json"));
    }

    #[test]
    fn appearance_selection_round_trips_and_tolerates_corrupt_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(APPEARANCE_FILE_NAME);
        for selection in [
            ThemeSelection::System,
            ThemeSelection::Light,
            ThemeSelection::Dark,
            ThemeSelection::File("One Dark Pro.json".to_owned()),
        ] {
            selection.save(&path);
            let text = fs::read_to_string(&path).unwrap();
            assert!(text.contains("[Appearance]"));
            assert!(text.contains(&format!("Theme={}", selection.token())));
            assert_eq!(ThemeSelection::load(&path), selection);
        }

        fs::write(&path, "garbage\n[Appearance]\nTheme=..\\evil.json\n").unwrap();
        assert_eq!(ThemeSelection::load(&path), ThemeSelection::System);
        fs::write(&path, "[Appearance]\nTheme=NotATheme\n").unwrap();
        assert_eq!(ThemeSelection::load(&path), ThemeSelection::System);
        fs::write(&path, "[Other]\nTheme=Dark\n").unwrap();
        assert_eq!(ThemeSelection::load(&path), ThemeSelection::System);
        assert_eq!(
            ThemeSelection::load(&dir.path().join("missing.ini")),
            ThemeSelection::System
        );
        assert_eq!(ThemeSelection::from_file_contents("not ini at all"), None);
        assert_eq!(
            ThemeSelection::from_file_contents("\u{feff}[appearance]\ntheme=dark\n"),
            Some(ThemeSelection::Dark)
        );
    }

    #[test]
    fn appearance_path_prefers_the_exe_folder_and_falls_back_to_local_app_data() {
        let exe = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let resolved =
            storage::resolve_state_path(APPEARANCE_FILE_NAME, Some(exe.path()), Some(local.path()))
                .unwrap();
        assert_eq!(resolved, exe.path().join(APPEARANCE_FILE_NAME));

        let not_a_dir = exe.path().join("not-a-dir.txt");
        fs::write(&not_a_dir, "x").unwrap();
        let resolved =
            storage::resolve_state_path(APPEARANCE_FILE_NAME, Some(&not_a_dir), Some(local.path()))
                .unwrap();
        assert_eq!(
            resolved,
            local.path().join("RipSaw").join(APPEARANCE_FILE_NAME)
        );
        assert!(
            storage::resolve_state_path(APPEARANCE_FILE_NAME, Some(&not_a_dir), None).is_none()
        );
        assert!(storage::resolve_state_path(APPEARANCE_FILE_NAME, None, None).is_none());

        // Saving through the fallback path creates the directory and round-trips.
        ThemeSelection::Dark.save(&resolved);
        assert_eq!(ThemeSelection::load(&resolved), ThemeSelection::Dark);
    }

    #[test]
    fn appearance_loads_the_legacy_file_until_a_ripsaw_file_exists() {
        let dir = tempfile::tempdir().unwrap();
        let primary = dir.path().join(APPEARANCE_FILE_NAME);
        let legacy = dir.path().join(LEGACY_APPEARANCE_FILE_NAME);
        ThemeSelection::Dark.save(&legacy);

        assert_eq!(
            ThemeSelection::load_with_fallback(Some(&primary), Some(&legacy)),
            ThemeSelection::Dark
        );

        ThemeSelection::Light.save(&primary);
        assert_eq!(
            ThemeSelection::load_with_fallback(Some(&primary), Some(&legacy)),
            ThemeSelection::Light
        );

        fs::write(&primary, "garbage\n[Appearance]\nTheme=NotATheme\n").unwrap();
        assert_eq!(
            ThemeSelection::load_with_fallback(Some(&primary), Some(&legacy)),
            ThemeSelection::System
        );
    }

    #[test]
    fn legacy_local_theme_folder_is_still_discovered() {
        let exe = tempfile::tempdir().unwrap();
        let local = tempfile::tempdir().unwrap();
        let legacy_themes = local.path().join("UltimateSearch").join("themes");
        fs::create_dir_all(&legacy_themes).unwrap();
        fs::write(
            legacy_themes.join("LegacyOnly.json"),
            r#"{"name":"Legacy Only","type":"light","colors":{}}"#,
        )
        .unwrap();

        let folders = theme_folders(Some(exe.path()), Some(local.path()));
        assert_eq!(
            folders,
            vec![
                exe.path().join("themes"),
                local.path().join("RipSaw").join("themes"),
                legacy_themes,
            ]
        );
        let themes = discover_themes(&folders);
        let legacy = themes
            .iter()
            .find(|theme| theme.file_name == "LegacyOnly.json")
            .unwrap();
        assert_eq!(legacy.display_name, "Legacy Only");
    }

    #[test]
    fn built_in_and_missing_file_selections_resolve_as_expected() {
        let theme = VscodeTheme::parse(
            r##"{"name":"One","type":"light","colors":{"editor.background":"#ffffff"}}"##,
        )
        .unwrap();
        let themes = vec![ThemeFile {
            file_name: "one.json".to_owned(),
            display_name: "One".to_owned(),
            theme,
        }];

        assert_eq!(
            resolve_selection(&ThemeSelection::System, &themes),
            ResolvedTheme::System
        );
        assert_eq!(
            resolve_selection(&ThemeSelection::Light, &themes),
            ResolvedTheme::BuiltIn { dark: false }
        );
        assert_eq!(
            resolve_selection(&ThemeSelection::Dark, &themes),
            ResolvedTheme::BuiltIn { dark: true }
        );
        match resolve_selection(&ThemeSelection::File("one.json".to_owned()), &themes) {
            ResolvedTheme::File(file) => assert!(!file.palette().dark),
            other => panic!("expected the file theme, got {other:?}"),
        }
        assert_eq!(
            resolve_selection(&ThemeSelection::File("missing.json".to_owned()), &themes),
            ResolvedTheme::System
        );

        let choices = theme_choices(&themes);
        assert!(choices
            .iter()
            .any(|choice| choice.label == "System (follow Windows)"));
        assert!(choices
            .iter()
            .any(|choice| choice.label == "RipSaw Light (Light)"));
        assert!(choices
            .iter()
            .any(|choice| choice.label == "RipSaw Dark (Dark)"));
        assert!(choices.iter().any(|choice| choice.label == "One (Light)"));

        assert_eq!(
            ThemeSelection::from_token("system"),
            Some(ThemeSelection::System)
        );
        assert_eq!(
            ThemeSelection::from_token("LIGHT"),
            Some(ThemeSelection::Light)
        );
        assert_eq!(
            ThemeSelection::from_token("Dark"),
            Some(ThemeSelection::Dark)
        );
        assert_eq!(ThemeSelection::from_token("..\\x.json"), None);
    }
}

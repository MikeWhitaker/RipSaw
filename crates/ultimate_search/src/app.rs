use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, Context, CornerRadius, CursorIcon, FontFamily, FontId, Key,
    Label, Layout, Margin, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextFormat,
    Theme, Ui, UiBuilder, Vec2, WidgetInfo, WidgetType,
};
use rg_search_core::{
    CaseMode, ContentOptions, FileCache, FileSearchResult, MatchMode, ResultLine, SearchControl,
    SearchOptions, SearchPlan, SearchSummary,
};

use crate::open::{open_with_default, ResolvedEditor};
use crate::settings::{strip_quotes, strip_verbatim_prefix, Startup};
use crate::suggestions::{
    self, DirectoryCache, History, HistoryField, LiveRootCache, TopLevelCache,
};
use crate::theme::{
    self, Palette, CHIP_HEIGHT, CONTROL_HEIGHT, FONT_CODE, FONT_HEADER, FONT_SMALL, FONT_SUMMARY,
    FONT_TITLE, FONT_UI, HAIRLINE_WIDTH, KEY_CAP_HEIGHT, RADIUS_BAR, RADIUS_CONTAINER,
    RADIUS_CONTROL, RADIUS_ROW, SPACE_1, SPACE_2, SPACE_3, SPACE_4, SUMMARY_HEIGHT,
};
use crate::themes::{self, ResolvedTheme, ThemeChoice, ThemeFile, ThemeSelection};
use crate::widgets::{self, ButtonRole, FieldCompletionState};

const MAX_MESSAGES_PER_FRAME: usize = 512;

const LABEL_COL_WIDTH: f32 = 36.0;
const SEGMENTED_WIDTH: f32 = 156.0;
const SEARCH_WIDTH: f32 = 70.0;
const CANCEL_WIDTH: f32 = 68.0;
const OPEN_WIDTH: f32 = 58.0;
const ACTION_GAP: f32 = SPACE_2;
const BROWSE_WIDTH: f32 = 76.0;
const FILTERS_WIDTH: f32 = 96.0;
const CONTEXT_STEPPER_WIDTH: f32 = 92.0;
const FILTER_LABEL_WIDTH: f32 = 64.0;
const RESULT_SIDE_PAD: f32 = SPACE_3;
const GUTTER_TEXT_GAP: f32 = SPACE_3;
const DISCLOSURE_SLOT: f32 = 16.0;
const DISCLOSURE_GAP: f32 = SPACE_1;
const SPINNER_AREA_WIDTH: f32 = 22.0;
const HEADER_COUNT_GAP: f32 = SPACE_3;
const ROW_VERTICAL_PAD: f32 = 4.0;
const MIN_RESULT_ROW_HEIGHT: f32 = 20.0;
const FILTER_PANEL_HEIGHT: f32 = SPACE_3 * 2.0 + CONTROL_HEIGHT * 2.0 + CHIP_HEIGHT + SPACE_2 * 2.0;

#[derive(Default)]
struct ControlActions {
    start_search: bool,
    cancel_search: bool,
    open_selected: bool,
}

/// Everything the Preferences window needs to render one frame. Keeping this
/// data separate makes the dialog layout testable without an app instance.
struct PreferenceData {
    palette: Palette,
    editor_label: String,
    history_path: Option<String>,
    history_count: usize,
    appearance_selection: ThemeSelection,
    theme_choices: Vec<ThemeChoice>,
    theme_count: usize,
    theme_folders_text: String,
}

#[derive(Default)]
struct PreferenceActions {
    picked_theme: Option<ThemeSelection>,
    reload_themes: bool,
    clear_history: bool,
    close_requested: bool,
}

enum SearchMessage {
    File(Arc<FileSearchResult>),
    Done(SearchSummary),
}

struct ActiveSearch {
    receiver: Receiver<SearchMessage>,
    control: Arc<SearchControl>,
    query: QueryDesc,
    started: Instant,
}

#[derive(Clone)]
struct QueryDesc {
    pattern: String,
    mode: MatchMode,
    case_mode: CaseMode,
    whole_word: bool,
}

impl QueryDesc {
    fn describe(&self) -> String {
        let mut details = vec![self.mode.label().to_string()];
        details.push(self.case_mode.label().to_string());
        if self.whole_word {
            details.push("whole word".to_string());
        }
        format!("\"{}\" ({})", self.pattern, details.join(", "))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Selection {
    Header(usize),
    Line {
        file: usize,
        block: usize,
        line: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowRef {
    Header(usize),
    Line {
        file: usize,
        block: usize,
        line: usize,
    },
    Gap,
    Spacer,
}

#[derive(Clone, Copy, Debug)]
enum SummaryTone {
    Verb,
    Label,
    Strong,
    Muted,
    Warning,
}

struct SummaryPart {
    text: String,
    tone: SummaryTone,
}

#[derive(Clone, Copy)]
enum CalloutKind {
    Warning,
    Error,
    Notice,
}

struct OpenTarget {
    path: PathBuf,
    line: u64,
    column: u64,
}

struct SuggestionState {
    find_field: FieldCompletionState,
    root_field: FieldCompletionState,
    file_name_field: FieldCompletionState,
    include_field: FieldCompletionState,
    exclude_field: FieldCompletionState,
    directory_cache: DirectoryCache,
    live_root_cache: LiveRootCache,
    top_level_cache: TopLevelCache,
    directory_result_root: Option<PathBuf>,
    result_extensions: BTreeSet<String>,
}

impl SuggestionState {
    fn new() -> Self {
        Self {
            find_field: FieldCompletionState::default(),
            root_field: FieldCompletionState::default(),
            file_name_field: FieldCompletionState::default(),
            include_field: FieldCompletionState::default(),
            exclude_field: FieldCompletionState::default(),
            directory_cache: DirectoryCache::new(),
            live_root_cache: LiveRootCache::default(),
            top_level_cache: TopLevelCache::new(),
            directory_result_root: None,
            result_extensions: BTreeSet::new(),
        }
    }
}

pub struct UltimateSearchApp {
    pattern: String,
    root: String,
    regex: bool,
    fuzzy_content: bool,
    case_sensitive: bool,
    smart_case: bool,
    whole_word: bool,
    file_name: String,
    fuzzy_file_names: bool,
    include_globs: String,
    exclude_globs: String,
    search_hidden: bool,
    respect_gitignore: bool,
    context_lines: usize,

    files: Vec<Arc<FileSearchResult>>,
    folded: Vec<bool>,
    rows: Vec<RowRef>,
    result_root: Option<PathBuf>,
    max_line_number_digits: usize,
    selection: Option<Selection>,
    cache: Arc<FileCache>,
    active: Option<ActiveSearch>,
    last_summary: Option<SearchSummary>,
    last_query: Option<QueryDesc>,
    error: Option<String>,
    notice: Option<String>,
    settings_warning: Option<String>,
    scroll_to_top: bool,
    focus_search: bool,
    filters_open: bool,
    preferences_open: bool,
    history: History,
    history_path: Option<PathBuf>,
    suggestions: SuggestionState,

    editor: Option<ResolvedEditor>,
    appearance_selection: ThemeSelection,
    appearance_path: Option<PathBuf>,
    themes: Vec<ThemeFile>,
    theme_folders: Vec<PathBuf>,
    dark: bool,
    palette: Palette,
    window_theme_applied: Option<bool>,

    #[cfg(feature = "perf-instrument")]
    perf_frame_index: u64,
    #[cfg(feature = "perf-instrument")]
    perf_last_frame: Option<Instant>,
    #[cfg(feature = "perf-instrument")]
    perf_search_start: Option<Instant>,
    #[cfg(feature = "perf-instrument")]
    perf_first_result_at: Option<Instant>,
    #[cfg(feature = "perf-instrument")]
    perf_first_painted: bool,
    #[cfg(feature = "perf-instrument")]
    perf_cancel_at: Option<Instant>,
    #[cfg(feature = "perf-instrument")]
    perf_done_at: Option<Instant>,
    #[cfg(feature = "perf-instrument")]
    perf_poll_messages: usize,
}

impl UltimateSearchApp {
    pub fn new(cc: &eframe::CreationContext<'_>, startup: Startup) -> Self {
        #[cfg(feature = "perf-instrument")]
        let perf_new_started = Instant::now();
        #[cfg(feature = "perf-instrument")]
        crate::perf::log("app_new_start", "");
        theme::configure(&cc.egui_ctx);
        let appearance_path = themes::default_appearance_path();
        let mut appearance_selection = appearance_path
            .as_deref()
            .map(ThemeSelection::load)
            .unwrap_or(ThemeSelection::System);
        let (theme_folders, themes) = themes::default_theme_catalog();
        let resolved = themes::resolve_selection(&appearance_selection, &themes);
        let (dark, palette, fixed) = match resolved {
            ResolvedTheme::System => {
                let dark = cc
                    .egui_ctx
                    .system_theme()
                    .map_or_else(theme::windows_is_dark, |theme| theme == Theme::Dark);
                (dark, Palette::for_dark(dark), false)
            }
            ResolvedTheme::BuiltIn { dark } => (dark, Palette::for_dark(dark), true),
            ResolvedTheme::File(file) => {
                let palette = file.palette();
                (palette.dark, palette, true)
            }
        };
        // A selected file theme that is missing or invalid resolves to System.
        if !fixed {
            appearance_selection = ThemeSelection::System;
        }
        theme::apply_appearance(&cc.egui_ctx, &palette, fixed, dark);
        let filters_open = startup.warning.is_some();
        let history_path = suggestions::default_history_path();
        let history = history_path
            .as_deref()
            .map(History::load)
            .unwrap_or_default();

        let mut app = UltimateSearchApp {
            pattern: startup.pattern,
            root: startup.root,
            regex: false,
            fuzzy_content: false,
            case_sensitive: false,
            smart_case: true,
            whole_word: false,
            file_name: String::new(),
            fuzzy_file_names: false,
            include_globs: String::new(),
            exclude_globs: String::new(),
            search_hidden: false,
            respect_gitignore: true,
            context_lines: 2,
            files: Vec::new(),
            folded: Vec::new(),
            rows: Vec::new(),
            result_root: None,
            max_line_number_digits: 2,
            selection: None,
            cache: Arc::new(FileCache::new(50_000)),
            active: None,
            last_summary: None,
            last_query: None,
            error: None,
            notice: None,
            settings_warning: startup.warning,
            scroll_to_top: false,
            focus_search: true,
            filters_open,
            preferences_open: false,
            history,
            history_path,
            suggestions: SuggestionState::new(),
            editor: startup.editor,
            appearance_selection,
            appearance_path,
            themes,
            theme_folders,
            dark,
            palette,
            window_theme_applied: None,
            #[cfg(feature = "perf-instrument")]
            perf_frame_index: 0,
            #[cfg(feature = "perf-instrument")]
            perf_last_frame: None,
            #[cfg(feature = "perf-instrument")]
            perf_search_start: None,
            #[cfg(feature = "perf-instrument")]
            perf_first_result_at: None,
            #[cfg(feature = "perf-instrument")]
            perf_first_painted: false,
            #[cfg(feature = "perf-instrument")]
            perf_cancel_at: None,
            #[cfg(feature = "perf-instrument")]
            perf_done_at: None,
            #[cfg(feature = "perf-instrument")]
            perf_poll_messages: 0,
        };
        if startup.auto_start {
            app.start_search();
        }
        #[cfg(feature = "perf-instrument")]
        crate::perf::log(
            "app_new_end",
            &format!(
                "\"duration_ms\":{:.3}",
                perf_new_started.elapsed().as_secs_f64() * 1000.0
            ),
        );
        app
    }

    fn sync_theme(&mut self, ctx: &Context) {
        if matches!(self.appearance_selection, ThemeSelection::System) {
            // Follow Windows exactly as before: egui's resolved theme drives
            // both the palette and the viewport title-bar theme.
            let dark = ctx.theme() == Theme::Dark;
            if dark != self.dark {
                self.dark = dark;
                self.palette = Palette::for_dark(dark);
            }
            if self.window_theme_applied != Some(dark) {
                self.window_theme_applied = Some(dark);
                self.send_window_theme(ctx, dark);
            }
        } else {
            // An explicit theme is fixed; OS theme changes must not overwrite
            // it. Keep the title bar aligned with the resolved theme type.
            let dark = self.dark;
            if self.window_theme_applied != Some(dark) {
                self.window_theme_applied = Some(dark);
                self.send_window_theme(ctx, dark);
            }
        }
    }

    fn send_window_theme(&self, ctx: &Context, dark: bool) {
        ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if dark {
            egui::SystemTheme::Dark
        } else {
            egui::SystemTheme::Light
        }));
    }

    /// Re-resolve the selected appearance and apply it to both the app palette
    /// and egui's own visuals. A missing/invalid file selection falls back to
    /// System.
    fn apply_appearance(&mut self, ctx: &Context) {
        let (dark, palette, fixed) =
            match themes::resolve_selection(&self.appearance_selection, &self.themes) {
                ResolvedTheme::System => {
                    let dark = ctx
                        .system_theme()
                        .map_or_else(theme::windows_is_dark, |theme| theme == Theme::Dark);
                    (dark, Palette::for_dark(dark), false)
                }
                ResolvedTheme::BuiltIn { dark } => (dark, Palette::for_dark(dark), true),
                ResolvedTheme::File(file) => {
                    let palette = file.palette();
                    (palette.dark, palette, true)
                }
            };
        if !fixed {
            self.appearance_selection = ThemeSelection::System;
        }
        self.dark = dark;
        self.palette = palette;
        theme::apply_appearance(ctx, &palette, fixed, dark);
    }

    /// Rescan the theme folders. The selected theme is re-resolved, so a theme
    /// that disappeared or became invalid falls back to System immediately.
    fn reload_themes(&mut self, ctx: &Context) {
        let (folders, themes) = themes::default_theme_catalog();
        self.theme_folders = folders;
        self.themes = themes;
        self.apply_appearance(ctx);
        ctx.request_repaint();
    }

    fn persist_appearance(&self) {
        if let Some(path) = &self.appearance_path {
            self.appearance_selection.save(path);
        }
    }

    fn set_error(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
        self.notice = None;
    }

    fn cancel_active(&mut self) {
        let has_active = self.active.is_some();
        if has_active {
            if let Some(active) = &self.active {
                active.control.cancel();
            }
            #[cfg(feature = "perf-instrument")]
            if self.perf_cancel_at.is_none() {
                self.perf_cancel_at = Some(Instant::now());
                let elapsed = self
                    .perf_search_start
                    .map_or(0.0, |start| start.elapsed().as_secs_f64() * 1000.0);
                crate::perf::log(
                    "cancel_requested",
                    &format!(
                        "\"search_elapsed_ms\":{elapsed:.3},\"files\":{},\"rows\":{}",
                        self.files.len(),
                        self.rows.len()
                    ),
                );
            }
        }
    }

    #[cfg(feature = "perf-instrument")]
    fn maybe_perf_cancel(&mut self) {
        let Some(limit) = crate::perf::env_u64("ULTIMATESEARCH_PERF_CANCEL_MS") else {
            return;
        };
        if self.perf_cancel_at.is_some() {
            return;
        }
        let should_cancel = self
            .active
            .as_ref()
            .is_some_and(|active| active.started.elapsed() >= Duration::from_millis(limit));
        if should_cancel {
            self.cancel_active();
        }
    }

    fn start_search(&mut self) {
        #[cfg(feature = "perf-instrument")]
        {
            self.perf_search_start = Some(Instant::now());
            self.perf_first_result_at = None;
            self.perf_first_painted = false;
            self.perf_cancel_at = None;
            self.perf_done_at = None;
            crate::perf::log(
                "search_start",
                &format!(
                    "\"pattern\":{},\"root\":{}",
                    crate::perf::jstr(&self.pattern),
                    crate::perf::jstr(&self.root)
                ),
            );
        }
        let raw_root = strip_quotes(self.root.trim());
        let root = match canonical_root(raw_root) {
            Ok(root) => root,
            Err(message) => {
                self.set_error(message);
                return;
            }
        };
        self.root = root.display().to_string();

        let mode = if self.fuzzy_content {
            MatchMode::Fuzzy
        } else if self.regex {
            MatchMode::Regex
        } else {
            MatchMode::Literal
        };
        let case_mode = if self.case_sensitive {
            CaseMode::Sensitive
        } else if self.smart_case {
            CaseMode::Smart
        } else {
            CaseMode::Insensitive
        };
        let content = ContentOptions {
            pattern: self.pattern.clone(),
            mode,
            case_mode,
            whole_word: self.whole_word && mode != MatchMode::Fuzzy,
        };
        let query = QueryDesc {
            pattern: self.pattern.clone(),
            mode,
            case_mode,
            whole_word: content.whole_word,
        };
        let result_root = root.clone();
        let options = SearchOptions {
            root,
            content: content.clone(),
            file_name: self.file_name.clone(),
            fuzzy_file_names: self.fuzzy_file_names,
            include_globs: self.include_globs.clone(),
            exclude_globs: self.exclude_globs.clone(),
            search_hidden: self.search_hidden,
            respect_gitignore: self.respect_gitignore,
            context_before: self.context_lines,
            context_after: self.context_lines,
        };

        #[cfg(feature = "perf-instrument")]
        let perf_plan_started = Instant::now();
        let plan = match SearchPlan::new(options) {
            Ok(plan) => plan,
            Err(err) => {
                self.set_error(err.to_string());
                return;
            }
        };
        #[cfg(feature = "perf-instrument")]
        crate::perf::log(
            "search_plan_ready",
            &format!(
                "\"plan_ms\":{:.3}",
                perf_plan_started.elapsed().as_secs_f64() * 1000.0
            ),
        );

        if let Some(active) = self.active.take() {
            active.control.cancel();
        }
        self.files.clear();
        self.folded.clear();
        self.rows.clear();
        self.suggestions.result_extensions.clear();
        self.result_root = Some(result_root);
        self.selection = None;
        self.max_line_number_digits = 2;
        self.last_summary = None;
        self.last_query = None;
        self.scroll_to_top = true;
        self.error = None;
        self.notice = None;

        let cache = self.cache.clone();
        let control = Arc::new(SearchControl::new());
        let worker_control = control.clone();
        let (sender, receiver) = mpsc::channel();
        let spawn_result = std::thread::Builder::new()
            .name("UltimateSearch-search".to_string())
            .spawn(move || {
                #[cfg(feature = "perf-instrument")]
                crate::perf::log("worker_start", "");
                #[cfg(feature = "perf-instrument")]
                let mut perf_first_sent = false;
                let summary = plan.run(Some(&cache), &worker_control, 0, |result| {
                    let sent = sender.send(SearchMessage::File(result)).is_ok();
                    #[cfg(feature = "perf-instrument")]
                    if sent && !perf_first_sent {
                        perf_first_sent = true;
                        crate::perf::log("worker_first_file_sent", "");
                    }
                    sent
                });
                #[cfg(feature = "perf-instrument")]
                crate::perf::log(
                    "worker_done",
                    &format!(
                        "\"files_scanned\":{},\"files_matched\":{},\"hits\":{},\"errors\":{},\"cancelled\":{}",
                        summary.files_scanned,
                        summary.files_matched,
                        summary.hits,
                        summary.errors,
                        summary.cancelled
                    ),
                );
                let _ = sender.send(SearchMessage::Done(summary));
            });
        match spawn_result {
            Ok(_) => {
                self.active = Some(ActiveSearch {
                    receiver,
                    control,
                    query,
                    started: Instant::now(),
                });
                self.record_history();
                #[cfg(feature = "perf-instrument")]
                crate::perf::log(
                    "search_worker_spawned",
                    &format!(
                        "\"search_elapsed_ms\":{:.3}",
                        self.perf_search_start
                            .map_or(0.0, |start| start.elapsed().as_secs_f64() * 1000.0)
                    ),
                );
            }
            Err(err) => {
                self.set_error(format!("Could not start the search worker: {err}"));
            }
        }
    }

    fn record_history(&mut self) {
        let changed = self.history.record_search(
            &self.pattern,
            &self.root,
            &self.file_name,
            &self.include_globs,
            &self.exclude_globs,
        );
        if changed {
            if let Some(path) = &self.history_path {
                self.history.save(path);
            }
        }
    }

    fn poll_search(&mut self) {
        #[cfg(feature = "perf-instrument")]
        {
            self.perf_poll_messages = 0;
        }
        let mut messages = Vec::new();
        let mut disconnected = false;
        if let Some(active) = self.active.as_ref() {
            loop {
                if messages.len() >= MAX_MESSAGES_PER_FRAME {
                    break;
                }
                match active.receiver.try_recv() {
                    Ok(message) => messages.push(message),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        #[cfg(feature = "perf-instrument")]
        {
            self.perf_poll_messages = messages.len();
        }
        for message in messages {
            match message {
                SearchMessage::File(file) => self.append_file(file),
                SearchMessage::Done(summary) => {
                    #[cfg(feature = "perf-instrument")]
                    {
                        let search_elapsed = self
                            .perf_search_start
                            .map_or(0.0, |start| start.elapsed().as_secs_f64() * 1000.0);
                        let poll_elapsed = self
                            .perf_search_start
                            .map_or(0.0, |start| start.elapsed().as_secs_f64() * 1000.0);
                        crate::perf::log(
                            "done_received",
                            &format!(
                                "\"search_elapsed_ms\":{search_elapsed:.3},\"files\":{},\"rows\":{},\"files_scanned\":{},\"files_matched\":{},\"hits\":{},\"cancelled\":{}",
                                self.files.len(),
                                self.rows.len(),
                                summary.files_scanned,
                                summary.files_matched,
                                summary.hits,
                                summary.cancelled
                            ),
                        );
                        if let Some(cancel_at) = self.perf_cancel_at {
                            crate::perf::log(
                                "cancel_to_done",
                                &format!(
                                    "\"latency_ms\":{:.3},\"done_at_search_ms\":{poll_elapsed:.3}",
                                    cancel_at.elapsed().as_secs_f64() * 1000.0
                                ),
                            );
                        }
                        self.perf_done_at = Some(Instant::now());
                    }
                    if let Some(active) = self.active.take() {
                        self.last_query = Some(active.query);
                        self.last_summary = Some(summary);
                    }
                }
            }
        }

        if disconnected {
            if let Some(active) = self.active.take() {
                let summary = SearchSummary {
                    files_scanned: active.control.files_scanned(),
                    files_matched: active.control.files_matched(),
                    hits: active.control.hits(),
                    errors: active.control.errors(),
                    elapsed: active.started.elapsed(),
                    cancelled: active.control.is_cancelled(),
                };
                self.last_query = Some(active.query);
                self.last_summary = Some(summary);
                self.set_error("The search worker stopped unexpectedly.");
                #[cfg(feature = "perf-instrument")]
                {
                    self.perf_done_at = Some(Instant::now());
                    crate::perf::log("worker_disconnected", "");
                }
            }
        }
    }

    fn append_file(&mut self, file: Arc<FileSearchResult>) {
        if file.matched_lines == 0 || file.blocks.is_empty() {
            return;
        }
        if let Some(extension) = file.path.extension().and_then(|ext| ext.to_str()) {
            self.suggestions
                .result_extensions
                .insert(extension.to_lowercase());
        }
        let file_index = self.files.len();
        self.folded.push(false);
        push_file_rows(&mut self.rows, file_index, &file, false);
        self.max_line_number_digits = self
            .max_line_number_digits
            .max(max_digits_for_result(&file));
        self.files.push(file);
        #[cfg(feature = "perf-instrument")]
        if self.perf_first_result_at.is_none() {
            self.perf_first_result_at = Some(Instant::now());
            let elapsed = self
                .perf_search_start
                .map_or(0.0, |start| start.elapsed().as_secs_f64() * 1000.0);
            crate::perf::log(
                "first_file_appended",
                &format!(
                    "\"search_elapsed_ms\":{elapsed:.3},\"files\":{},\"rows\":{}",
                    self.files.len(),
                    self.rows.len()
                ),
            );
        }
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        for (file_index, file) in self.files.iter().enumerate() {
            let folded = self.folded.get(file_index).copied().unwrap_or(false);
            push_file_rows(&mut self.rows, file_index, file, folded);
        }
    }

    fn toggle_file_fold(&mut self, file_index: usize) {
        let Some(folded) = self.folded.get_mut(file_index) else {
            return;
        };
        *folded = !*folded;
        let now_folded = *folded;
        if now_folded {
            if let Some(Selection::Line { file, .. }) = self.selection {
                if file == file_index {
                    self.selection = Some(Selection::Header(file_index));
                }
            }
        }
        self.rebuild_rows();
    }

    fn open_selection(&mut self, selection: Selection) {
        let Some(target) = self.selection_target(selection) else {
            self.set_error("The selected result is no longer available.");
            return;
        };
        let outcome = if let Some(editor) = &self.editor {
            editor.open(&target.path, target.line, target.column)
        } else {
            open_with_default(&target.path).map(|message| {
                format!(
                    "{message}. Configure [Editor] Command in UltimateSearch.ini to open at the exact line."
                )
            })
        };
        match outcome {
            Ok(message) => {
                self.error = None;
                self.notice = Some(message);
            }
            Err(message) => self.set_error(message),
        }
    }

    fn selection_target(&self, selection: Selection) -> Option<OpenTarget> {
        match selection {
            Selection::Header(file_index) => {
                let file = self.files.get(file_index)?;
                let line = file
                    .blocks
                    .iter()
                    .flat_map(|block| block.lines.iter())
                    .find(|line| line.is_match)
                    .or_else(|| file.blocks.first().and_then(|block| block.lines.first()))?;
                Some(OpenTarget {
                    path: file.path.clone(),
                    line: line.number,
                    column: first_column(line),
                })
            }
            Selection::Line { file, block, line } => {
                let file = self.files.get(file)?;
                let line = file.blocks.get(block)?.lines.get(line)?;
                Some(OpenTarget {
                    path: file.path.clone(),
                    line: line.number,
                    column: first_column(line),
                })
            }
        }
    }

    fn render_menu_bar(&mut self, ctx: &Context) {
        let palette = self.palette;
        egui::TopBottomPanel::top("menu_bar")
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(palette.app_bg)
                    .inner_margin(Margin::symmetric(SPACE_3 as i8, 0)),
            )
            .show(ctx, |ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), CONTROL_HEIGHT),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = SPACE_1;
                        let response = widgets::menu_bar_item(ui, "Preferences", &palette);
                        if widgets::activated(ui, &response) {
                            self.preferences_open = true;
                        }
                    },
                );
            });
    }

    fn render_preferences_window(&mut self, ctx: &Context) {
        if !self.preferences_open {
            return;
        }
        let data = PreferenceData {
            palette: self.palette,
            editor_label: self
                .editor
                .as_ref()
                .map_or("System default", |editor| editor.label.as_str())
                .to_owned(),
            history_path: self
                .history_path
                .as_ref()
                .map(|path| path.display().to_string()),
            history_count: self.history.total_entries(),
            appearance_selection: self.appearance_selection.clone(),
            theme_choices: themes::theme_choices(&self.themes),
            theme_count: self.themes.len(),
            theme_folders_text: self
                .theme_folders
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        };
        let mut open = self.preferences_open;
        let actions = preferences_window(ctx, &mut open, &data);
        if actions.reload_themes {
            self.reload_themes(ctx);
        }
        if let Some(selection) = actions.picked_theme {
            self.appearance_selection = selection;
            self.apply_appearance(ctx);
            self.persist_appearance();
            ctx.request_repaint();
        }
        if actions.clear_history {
            self.clear_history();
        }
        self.preferences_open = open;
    }

    fn clear_history(&mut self) {
        self.history = History::default();
        if let Some(path) = &self.history_path {
            self.history.save(path);
        }
        self.suggestions.find_field = FieldCompletionState::default();
        self.suggestions.root_field = FieldCompletionState::default();
        self.suggestions.file_name_field = FieldCompletionState::default();
        self.suggestions.include_field = FieldCompletionState::default();
        self.suggestions.exclude_field = FieldCompletionState::default();
    }

    fn active_filter_count(&self) -> usize {
        count_active_filters(
            &self.file_name,
            self.fuzzy_file_names,
            &self.include_globs,
            &self.exclude_globs,
            self.search_hidden,
            self.respect_gitignore,
        )
    }

    fn render_controls(&mut self, ui: &mut Ui) -> ControlActions {
        let mut actions = ControlActions::default();
        let palette = self.palette;
        ui.spacing_mut().item_spacing.y = SPACE_2;

        let content_width = ui.available_width();
        let action_group_width = SEARCH_WIDTH + ACTION_GAP + CANCEL_WIDTH + ACTION_GAP + OPEN_WIDTH;
        let field_left_offset = LABEL_COL_WIDTH + SPACE_2;
        let right_of_field = SPACE_2 + SEGMENTED_WIDTH + SPACE_2 + action_group_width;
        let field_width = (content_width - field_left_offset - right_of_field).max(120.0);
        let field_height = CONTROL_HEIGHT;

        // Find row.
        let (_, row_rect) = ui.allocate_space(Vec2::new(content_width, CONTROL_HEIGHT));
        let row_center_y = row_rect.center().y;
        ui.painter().text(
            Pos2::new(row_rect.left(), row_center_y),
            Align2::LEFT_CENTER,
            "Find",
            widgets::ui_font(FONT_UI),
            palette.text,
        );
        let find_rect = Rect::from_min_size(
            Pos2::new(row_rect.left() + field_left_offset, row_rect.top()),
            Vec2::new(field_width, field_height),
        );
        let find_response = {
            let history = &self.history;
            let field_state = &mut self.suggestions.find_field;
            let pattern = &mut self.pattern;
            let mut candidate = |value: &str, _gained: bool| {
                suggestions::suggest_find(value, history.entries(HistoryField::Find))
            };
            widgets::text_field(
                ui,
                find_rect,
                pattern,
                "Search text (literal, regex, or fuzzy)",
                &palette,
                field_state,
                &mut candidate,
            )
        };
        let enter = ui.input(|input| input.key_pressed(Key::Enter));
        if (find_response.has_focus() || find_response.lost_focus()) && enter {
            actions.start_search = true;
        }
        if self.focus_search {
            find_response.request_focus();
            self.focus_search = false;
        }

        let segment_rect = Rect::from_min_size(
            Pos2::new(find_rect.right() + SPACE_2, row_rect.top()),
            Vec2::new(SEGMENTED_WIDTH, field_height),
        );
        let selected_mode = if self.fuzzy_content {
            2
        } else if self.regex {
            1
        } else {
            0
        };
        if let Some(mode) = widgets::segmented_control(
            ui,
            segment_rect,
            ["Text", "Regex", "Fuzzy"],
            [
                "Literal text matching",
                "Regular expression matching",
                "Fuzzy content matching: query characters in order",
            ],
            selected_mode,
            &palette,
        ) {
            match mode {
                0 => {
                    self.regex = false;
                    self.fuzzy_content = false;
                }
                1 => {
                    self.regex = true;
                    self.fuzzy_content = false;
                }
                _ => {
                    self.fuzzy_content = true;
                    self.regex = false;
                }
            }
        }

        let mut x = row_rect.right() - action_group_width;
        let search_rect = Rect::from_min_size(
            Pos2::new(x, row_rect.top()),
            Vec2::new(SEARCH_WIDTH, field_height),
        );
        let search_role = if self.active.is_some() {
            ButtonRole::Secondary
        } else {
            ButtonRole::Primary
        };
        let search_response = widgets::action_button(
            ui,
            search_rect,
            "Search",
            search_role,
            true,
            &palette,
            Some("Start a search (Enter in Find or In)"),
        );
        if widgets::activated(ui, &search_response) {
            actions.start_search = true;
        }

        x = search_rect.right() + ACTION_GAP;
        let cancel_rect = Rect::from_min_size(
            Pos2::new(x, row_rect.top()),
            Vec2::new(CANCEL_WIDTH, field_height),
        );
        let cancel_role = if self.active.is_some() {
            ButtonRole::Primary
        } else {
            ButtonRole::Secondary
        };
        let cancel_response = widgets::action_button(
            ui,
            cancel_rect,
            "Cancel",
            cancel_role,
            self.active.is_some(),
            &palette,
            Some("Cancel the running search (Esc)"),
        );
        if widgets::activated(ui, &cancel_response) {
            actions.cancel_search = true;
        }

        x = cancel_rect.right() + ACTION_GAP;
        let open_rect = Rect::from_min_size(
            Pos2::new(x, row_rect.top()),
            Vec2::new(OPEN_WIDTH, field_height),
        );
        let open_response = widgets::action_button(
            ui,
            open_rect,
            "Open",
            ButtonRole::Secondary,
            self.selection.is_some(),
            &palette,
            Some("Open the selected hit in your editor"),
        );
        if widgets::activated(ui, &open_response) {
            actions.open_selected = true;
        }

        // Location row.
        let (_, row_rect) = ui.allocate_space(Vec2::new(content_width, CONTROL_HEIGHT));
        let row_center_y = row_rect.center().y;
        ui.painter().text(
            Pos2::new(row_rect.left(), row_center_y),
            Align2::LEFT_CENTER,
            "In",
            widgets::ui_font(FONT_UI),
            palette.text,
        );
        let location_rect = Rect::from_min_size(
            Pos2::new(row_rect.left() + field_left_offset, row_rect.top()),
            Vec2::new(field_width, field_height),
        );
        let location_response = {
            let history = &self.history;
            let field_state = &mut self.suggestions.root_field;
            let directory_cache = &mut self.suggestions.directory_cache;
            let previous_result_root = &mut self.suggestions.directory_result_root;
            let result_root = self.result_root.as_deref();
            let root = &mut self.root;
            let mut candidate = |value: &str, gained: bool| {
                let refresh = gained || previous_result_root.as_deref() != result_root;
                if refresh {
                    *previous_result_root = result_root.map(Path::to_path_buf);
                }
                suggestions::suggest_search_folder(
                    value,
                    history.entries(HistoryField::Folder),
                    directory_cache,
                    refresh,
                )
            };
            widgets::text_field(
                ui,
                location_rect,
                root,
                "Search folder",
                &palette,
                field_state,
                &mut candidate,
            )
        };
        let enter = ui.input(|input| input.key_pressed(Key::Enter));
        if (location_response.has_focus() || location_response.lost_focus()) && enter {
            actions.start_search = true;
        }

        let browse_rect = Rect::from_min_size(
            Pos2::new(row_rect.right() - BROWSE_WIDTH, row_rect.top()),
            Vec2::new(BROWSE_WIDTH, field_height),
        );
        let browse_response = widgets::action_button(
            ui,
            browse_rect,
            "Browse",
            ButtonRole::Secondary,
            true,
            &palette,
            Some("Choose a search folder"),
        );
        if widgets::activated(ui, &browse_response) {
            let mut dialog = rfd::FileDialog::new().set_title("Choose a search folder");
            let current = Path::new(strip_quotes(self.root.trim()));
            if current.is_dir() {
                dialog = dialog.set_directory(current);
            }
            if let Some(folder) = dialog.pick_folder() {
                self.root = folder.display().to_string();
            }
        }

        // Options row.
        let (_, row_rect) = ui.allocate_space(Vec2::new(content_width, CONTROL_HEIGHT));
        let mut x = row_rect.left() + field_left_offset;
        let chip_top = row_rect.center().y - CHIP_HEIGHT * 0.5;

        let chip_width = widgets::chip_width(ui, "Case sensitive");
        let case_rect =
            Rect::from_min_size(Pos2::new(x, chip_top), Vec2::new(chip_width, CHIP_HEIGHT));
        let case_response = widgets::toggle_chip(
            ui,
            case_rect,
            "Case sensitive",
            self.case_sensitive,
            true,
            &palette,
            Some("Match letter case"),
        );
        if widgets::activated(ui, &case_response) {
            self.case_sensitive = !self.case_sensitive;
            if self.case_sensitive {
                self.smart_case = false;
            }
        }
        x += chip_width + SPACE_2;

        let chip_width = widgets::chip_width(ui, "Smart case");
        let smart_rect =
            Rect::from_min_size(Pos2::new(x, chip_top), Vec2::new(chip_width, CHIP_HEIGHT));
        let smart_response = widgets::toggle_chip(
            ui,
            smart_rect,
            "Smart case",
            self.smart_case,
            true,
            &palette,
            Some("Match case only when the query contains uppercase letters"),
        );
        if widgets::activated(ui, &smart_response) {
            self.smart_case = !self.smart_case;
            if self.smart_case {
                self.case_sensitive = false;
            }
        }
        x += chip_width + SPACE_2;

        let chip_width = widgets::chip_width(ui, "Whole word");
        let whole_rect =
            Rect::from_min_size(Pos2::new(x, chip_top), Vec2::new(chip_width, CHIP_HEIGHT));
        let whole_enabled = !self.fuzzy_content;
        let whole_response = widgets::toggle_chip(
            ui,
            whole_rect,
            "Whole word",
            self.whole_word,
            whole_enabled,
            &palette,
            Some(if whole_enabled {
                "Match complete words only"
            } else {
                "Whole word is unavailable in Fuzzy mode"
            }),
        );
        if whole_enabled && widgets::activated(ui, &whole_response) {
            self.whole_word = !self.whole_word;
        }
        x += chip_width + SPACE_2;

        // Context stepper follows the chips as one compact group.
        x += SPACE_2;
        let context_font = widgets::ui_font(FONT_UI);
        let context_label = "Context";
        let context_width = ui.fonts(|fonts| {
            fonts
                .layout_no_wrap(
                    context_label.to_owned(),
                    context_font.clone(),
                    palette.muted,
                )
                .size()
                .x
        });
        ui.painter().text(
            Pos2::new(x, row_rect.center().y),
            Align2::LEFT_CENTER,
            context_label,
            context_font,
            palette.muted,
        );
        x += context_width + SPACE_2;
        let stepper_rect = Rect::from_min_size(
            Pos2::new(x, row_rect.top()),
            Vec2::new(CONTEXT_STEPPER_WIDTH, CONTROL_HEIGHT),
        );
        widgets::context_stepper(ui, stepper_rect, &mut self.context_lines, &palette);

        // Filters disclosure at the right end of the options row.
        let filter_count = self.active_filter_count();
        let filters_tooltip = if self.filters_open {
            format!("Hide filters ({filter_count} active)")
        } else {
            format!("Show filters ({filter_count} active)")
        };
        let filters_rect = Rect::from_min_size(
            Pos2::new(row_rect.right() - FILTERS_WIDTH, row_rect.top()),
            Vec2::new(FILTERS_WIDTH, CONTROL_HEIGHT),
        );
        let filters_response = widgets::filters_button(
            ui,
            filters_rect,
            filter_count,
            self.filters_open,
            &palette,
            Some(&filters_tooltip),
        );
        if widgets::activated(ui, &filters_response) {
            self.filters_open = !self.filters_open;
        }

        if self.filters_open {
            let (_, panel_rect) = ui.allocate_space(Vec2::new(content_width, FILTER_PANEL_HEIGHT));
            ui.painter().rect(
                panel_rect,
                CornerRadius::same(RADIUS_CONTAINER),
                palette.app_bg,
                Stroke::new(HAIRLINE_WIDTH, palette.border),
                StrokeKind::Inside,
            );
            self.render_filters(ui, panel_rect, &palette);
        }

        actions
    }

    fn render_filters(&mut self, ui: &mut Ui, panel_rect: Rect, palette: &Palette) {
        let inner = panel_rect.shrink(SPACE_3);
        let inner_width = inner.width();
        let column_width = ((inner_width - SPACE_4) * 0.5).max(0.0);
        let field_width = (column_width - FILTER_LABEL_WIDTH - SPACE_2).max(80.0);
        let right_column_left = column_width + SPACE_4;

        // Row 1: File name and Include.
        let row_rect = Rect::from_min_size(inner.min, Vec2::new(inner_width, CONTROL_HEIGHT));
        let row_center_y = row_rect.center().y;
        let label_font = widgets::ui_font(FONT_SMALL);
        ui.painter().text(
            Pos2::new(row_rect.left(), row_center_y),
            Align2::LEFT_CENTER,
            "File name",
            label_font.clone(),
            palette.muted,
        );
        let file_name_rect = Rect::from_min_size(
            Pos2::new(
                row_rect.left() + FILTER_LABEL_WIDTH + SPACE_2,
                row_rect.top(),
            ),
            Vec2::new(field_width, CONTROL_HEIGHT),
        );
        {
            let root_field = &self.root;
            let result_root = self.result_root.as_deref();
            let history = &self.history;
            let extensions = &self.suggestions.result_extensions;
            let live_root_cache = &mut self.suggestions.live_root_cache;
            let top_level_cache = &mut self.suggestions.top_level_cache;
            let field_state = &mut self.suggestions.file_name_field;
            let file_name = &mut self.file_name;
            let mut candidate = |value: &str, gained: bool| {
                let live = live_file_glob_candidates(
                    root_field,
                    result_root,
                    extensions,
                    live_root_cache,
                    top_level_cache,
                    gained,
                );
                suggestions::suggest_glob(
                    value,
                    history.entries(HistoryField::FileName),
                    &live,
                    false,
                )
            };
            widgets::text_field(
                ui,
                file_name_rect,
                file_name,
                "*.rs; utils",
                palette,
                field_state,
                &mut candidate,
            );
        }

        let include_label_left = row_rect.left() + right_column_left;
        ui.painter().text(
            Pos2::new(include_label_left, row_center_y),
            Align2::LEFT_CENTER,
            "Include",
            label_font.clone(),
            palette.muted,
        );
        let include_rect = Rect::from_min_size(
            Pos2::new(
                include_label_left + FILTER_LABEL_WIDTH + SPACE_2,
                row_rect.top(),
            ),
            Vec2::new(field_width, CONTROL_HEIGHT),
        );
        {
            let root_field = &self.root;
            let result_root = self.result_root.as_deref();
            let history = &self.history;
            let extensions = &self.suggestions.result_extensions;
            let live_root_cache = &mut self.suggestions.live_root_cache;
            let top_level_cache = &mut self.suggestions.top_level_cache;
            let field_state = &mut self.suggestions.include_field;
            let include_globs = &mut self.include_globs;
            let mut candidate = |value: &str, gained: bool| {
                let live = live_file_glob_candidates(
                    root_field,
                    result_root,
                    extensions,
                    live_root_cache,
                    top_level_cache,
                    gained,
                );
                suggestions::suggest_glob(
                    value,
                    history.entries(HistoryField::Include),
                    &live,
                    false,
                )
            };
            widgets::text_field(
                ui,
                include_rect,
                include_globs,
                "*.rs; *.toml",
                palette,
                field_state,
                &mut candidate,
            );
        }

        // Row 2: Exclude and Fuzzy file names.
        let row_rect = Rect::from_min_size(
            Pos2::new(inner.left(), row_rect.bottom() + SPACE_2),
            Vec2::new(inner_width, CONTROL_HEIGHT),
        );
        let row_center_y = row_rect.center().y;
        ui.painter().text(
            Pos2::new(row_rect.left(), row_center_y),
            Align2::LEFT_CENTER,
            "Exclude",
            label_font.clone(),
            palette.muted,
        );
        let exclude_rect = Rect::from_min_size(
            Pos2::new(
                row_rect.left() + FILTER_LABEL_WIDTH + SPACE_2,
                row_rect.top(),
            ),
            Vec2::new(field_width, CONTROL_HEIGHT),
        );
        {
            let root_field = &self.root;
            let result_root = self.result_root.as_deref();
            let history = &self.history;
            let live_root_cache = &mut self.suggestions.live_root_cache;
            let top_level_cache = &mut self.suggestions.top_level_cache;
            let field_state = &mut self.suggestions.exclude_field;
            let exclude_globs = &mut self.exclude_globs;
            let mut candidate = |value: &str, gained: bool| {
                let context = live_root_cache.resolve(root_field, result_root, gained);
                let mut live = Vec::new();
                if let Some(root) = context.effective_root.as_deref() {
                    let listing = top_level_cache.listing(root, gained);
                    live =
                        suggestions::noise_dir_candidates(listing.dirs.iter().map(String::as_str));
                }
                suggestions::suggest_glob(
                    value,
                    history.entries(HistoryField::Exclude),
                    &live,
                    true,
                )
            };
            widgets::text_field(
                ui,
                exclude_rect,
                exclude_globs,
                "target; node_modules",
                palette,
                field_state,
                &mut candidate,
            );
        }

        let fuzzy_width = widgets::chip_width(ui, "Fuzzy file names");
        let fuzzy_rect = Rect::from_min_size(
            Pos2::new(
                row_rect.left() + right_column_left + FILTER_LABEL_WIDTH + SPACE_2,
                row_center_y - CHIP_HEIGHT * 0.5,
            ),
            Vec2::new(fuzzy_width, CHIP_HEIGHT),
        );
        let fuzzy_response = widgets::toggle_chip(
            ui,
            fuzzy_rect,
            "Fuzzy file names",
            self.fuzzy_file_names,
            true,
            palette,
            Some("Match file-name characters in order, or as a path subsequence"),
        );
        if widgets::activated(ui, &fuzzy_response) {
            self.fuzzy_file_names = !self.fuzzy_file_names;
        }

        // Row 3: two quiet toggles and the detected editor.
        let row_rect = Rect::from_min_size(
            Pos2::new(inner.left(), row_rect.bottom() + SPACE_2),
            Vec2::new(inner_width, CHIP_HEIGHT),
        );
        let mut x = row_rect.left();
        let chip_top = row_rect.top();

        let hidden_width = widgets::chip_width(ui, "Search hidden files");
        let hidden_rect =
            Rect::from_min_size(Pos2::new(x, chip_top), Vec2::new(hidden_width, CHIP_HEIGHT));
        let hidden_response = widgets::toggle_chip(
            ui,
            hidden_rect,
            "Search hidden files",
            self.search_hidden,
            true,
            palette,
            Some("Include hidden files and dotfiles"),
        );
        if widgets::activated(ui, &hidden_response) {
            self.search_hidden = !self.search_hidden;
        }
        x += hidden_width + SPACE_2;

        let gitignore_width = widgets::chip_width(ui, "Respect .gitignore");
        let gitignore_rect = Rect::from_min_size(
            Pos2::new(x, chip_top),
            Vec2::new(gitignore_width, CHIP_HEIGHT),
        );
        let gitignore_response = widgets::toggle_chip(
            ui,
            gitignore_rect,
            "Respect .gitignore",
            self.respect_gitignore,
            true,
            palette,
            Some("Honor .gitignore and .ignore rules"),
        );
        if widgets::activated(ui, &gitignore_response) {
            self.respect_gitignore = !self.respect_gitignore;
        }
        x += gitignore_width + SPACE_2;

        let editor_label = self
            .editor
            .as_ref()
            .map_or("system default", |editor| editor.label.as_str());
        let editor_text = format!("Open with: {editor_label}");
        let available = (row_rect.right() - x).max(0.0);
        if available > 0.0 {
            let galley = widgets::truncated_galley(
                ui,
                &editor_text,
                &widgets::ui_font(FONT_SMALL),
                palette.muted,
                available,
            );
            let pos = Pos2::new(
                row_rect.right() - galley.size().x,
                row_rect.center().y - galley.size().y * 0.5,
            );
            ui.painter().galley(pos, galley.clone(), palette.muted);
            let hit_rect = Rect::from_min_size(pos, galley.size());
            ui.interact(hit_rect, ui.id().with("open_with_label"), Sense::hover())
                .on_hover_text(
                    "Override with [Editor] Command in UltimateSearch.ini next to the app.",
                );
        }
    }

    fn paint_summary(&self, ui: &mut Ui, rect: Rect, palette: &Palette) {
        let content_left = rect.left() + SPACE_3;
        let active = self.active.is_some();
        let text_left = content_left + if active { SPINNER_AREA_WIDTH } else { 0.0 };
        let max_width = (rect.right() - SPACE_3 - text_left).max(0.0);
        let center_y = rect.center().y;
        let font = widgets::ui_font(FONT_SUMMARY);

        if active {
            let spinner_rect =
                Rect::from_center_size(Pos2::new(content_left + 7.0, center_y), Vec2::splat(14.0));
            let mut child = ui.new_child(
                UiBuilder::new()
                    .max_rect(spinner_rect)
                    .layout(Layout::centered_and_justified(egui::Direction::TopDown)),
            );
            child.add(egui::Spinner::new().size(14.0).color(palette.accent));
        }

        let mut prefix = Vec::new();
        let mut suffix = Vec::new();
        let query;
        if let Some(active) = &self.active {
            let scanned = active.control.files_scanned();
            let matched = active.control.files_matched();
            let hits = active.control.hits();
            push_summary(&mut prefix, SummaryTone::Verb, "Searching ");
            push_summary(&mut prefix, SummaryTone::Strong, format_count(scanned));
            push_summary(&mut prefix, SummaryTone::Label, " files ");
            query = format!("for {}", active.query.describe());
            if hits > 0 {
                push_summary(&mut suffix, SummaryTone::Muted, " · ");
                push_summary(&mut suffix, SummaryTone::Strong, format_count(hits));
                push_summary(&mut suffix, SummaryTone::Label, " hits in ");
                push_summary(&mut suffix, SummaryTone::Strong, format_count(matched));
                push_summary(&mut suffix, SummaryTone::Label, " files");
            }
        } else if let (Some(summary), Some(last_query)) = (&self.last_summary, &self.last_query) {
            if summary.cancelled {
                push_summary(&mut prefix, SummaryTone::Verb, "Stopped after ");
            } else {
                push_summary(&mut prefix, SummaryTone::Verb, "Searched ");
            }
            push_summary(
                &mut prefix,
                SummaryTone::Strong,
                format_count(summary.files_scanned),
            );
            push_summary(&mut prefix, SummaryTone::Label, " files ");
            query = format!("for {}", last_query.describe());
            if summary.hits > 0 {
                push_summary(&mut suffix, SummaryTone::Muted, " · ");
                push_summary(&mut suffix, SummaryTone::Strong, format_count(summary.hits));
                push_summary(&mut suffix, SummaryTone::Label, " hits in ");
                push_summary(
                    &mut suffix,
                    SummaryTone::Strong,
                    format_count(summary.files_matched),
                );
                push_summary(&mut suffix, SummaryTone::Label, " files");
            } else if !summary.cancelled {
                push_summary(&mut suffix, SummaryTone::Muted, " · no matches");
            }
            if summary.errors > 0 {
                push_summary(&mut suffix, SummaryTone::Muted, " · ");
                push_summary(
                    &mut suffix,
                    SummaryTone::Warning,
                    format_count(summary.errors),
                );
                push_summary(&mut suffix, SummaryTone::Label, " unreadable");
            }
            push_summary(&mut suffix, SummaryTone::Muted, " · ");
            push_summary(
                &mut suffix,
                SummaryTone::Muted,
                format!("{:.2} s", summary.elapsed.as_secs_f64()),
            );
        } else {
            let galley = widgets::truncated_galley(ui, "Ready", &font, palette.muted, max_width);
            ui.painter().galley(
                Pos2::new(text_left, center_y - galley.size().y * 0.5),
                galley,
                palette.muted,
            );
            return;
        }

        let prefix_galley = summary_galley(ui, &prefix, &font, palette, f32::INFINITY);
        let suffix_galley = summary_galley(ui, &suffix, &font, palette, f32::INFINITY);
        let query_width = (max_width - prefix_galley.size().x - suffix_galley.size().x).max(0.0);
        let query_galley = if query_width >= 12.0 {
            widgets::truncated_galley(ui, &query, &font, palette.muted, query_width)
        } else {
            ui.fonts(|fonts| fonts.layout_no_wrap(String::new(), font.clone(), palette.muted))
        };

        let mut x = text_left;
        for (galley, color) in [
            (prefix_galley, palette.text),
            (query_galley, palette.muted),
            (suffix_galley, palette.text),
        ] {
            if galley.size().x <= 0.0 {
                continue;
            }
            let pos = Pos2::new(x, center_y - galley.size().y * 0.5);
            ui.painter().galley(pos, galley.clone(), color);
            x += galley.size().x;
        }
    }

    fn paint_callouts(&self, ui: &mut Ui, palette: &Palette) {
        if let Some(warning) = &self.settings_warning {
            paint_callout(ui, CalloutKind::Warning, warning, palette);
        }
        if let Some(error) = &self.error {
            paint_callout(ui, CalloutKind::Error, error, palette);
        }
        if let Some(notice) = &self.notice {
            paint_callout(ui, CalloutKind::Notice, notice, palette);
        }
    }

    fn empty_state_data(&self) -> Option<(String, String)> {
        if self.active.is_some() {
            return None;
        }
        if let Some(summary) = &self.last_summary {
            if summary.hits > 0 {
                return None;
            }
            let title = if summary.cancelled {
                "Search cancelled"
            } else {
                "No matches"
            };
            let detail = if summary.cancelled {
                "The search stopped before any matches were found.".to_string()
            } else if summary.errors > 0 {
                format!(
                    "{} files could not be read. Try different text or broaden the search.",
                    format_count(summary.errors)
                )
            } else {
                "Try different text or broaden the folder or filters.".to_string()
            };
            return Some((title.to_string(), detail));
        }
        if self.error.is_some() {
            return None;
        }
        Some((
            "Find text across a folder".to_string(),
            "Type a query, choose a folder, then press Enter.".to_string(),
        ))
    }

    fn render_empty_state(&self, ui: &mut Ui, palette: &Palette, title: &str, detail: &str) {
        let available_height = ui.available_height().max(0.0);
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), available_height),
            Layout::top_down(Align::Center),
            |ui| {
                ui.add_space((available_height * 0.18).clamp(SPACE_4, 96.0));
                ui.add(
                    Label::new(
                        RichText::new(title)
                            .font(widgets::ui_font(FONT_TITLE))
                            .color(palette.text_strong),
                    )
                    .selectable(false),
                );
                ui.add_space(SPACE_1);
                ui.add(
                    Label::new(
                        RichText::new(detail)
                            .font(widgets::ui_font(FONT_UI))
                            .color(palette.muted),
                    )
                    .selectable(false)
                    .wrap(),
                );
                ui.add_space(SPACE_4);

                let (_, key_rect) =
                    ui.allocate_space(Vec2::new(ui.available_width(), KEY_CAP_HEIGHT));
                widgets::key_hint_row(
                    ui,
                    key_rect.center().x,
                    key_rect.center().y,
                    &[("Enter", "Search"), ("Esc", "Cancel")],
                    palette,
                );
                ui.add_space(SPACE_3);

                let editor_label = self
                    .editor
                    .as_ref()
                    .map_or("system default", |editor| editor.label.as_str());
                let editor_response = ui.add(
                    Label::new(
                        RichText::new(format!("Open with: {editor_label}"))
                            .font(widgets::ui_font(FONT_SMALL))
                            .color(palette.muted),
                    )
                    .selectable(false)
                    .sense(Sense::hover()),
                );
                editor_response.on_hover_text(
                    "Override with [Editor] Command in UltimateSearch.ini next to the app.",
                );
            },
        );
    }

    fn render_results(&mut self, ui: &mut Ui) -> Option<Selection> {
        let palette = self.palette;
        let panel_rect = ui.max_rect();
        ui.painter().hline(
            panel_rect.x_range(),
            panel_rect.top(),
            Stroke::new(HAIRLINE_WIDTH, palette.border),
        );

        let (_, summary_rect) = ui.allocate_space(Vec2::new(ui.available_width(), SUMMARY_HEIGHT));
        self.paint_summary(ui, summary_rect, &palette);
        self.paint_callouts(ui, &palette);
        ui.add_space(SPACE_1);

        let active = self.active.is_some();
        if self.rows.is_empty() {
            if !active {
                if let Some((title, detail)) = self.empty_state_data() {
                    self.render_empty_state(ui, &palette, &title, &detail);
                }
            }
            return None;
        }

        let code_font = FontId::new(FONT_CODE, FontFamily::Monospace);
        let header_font = FontId::new(FONT_HEADER, FontFamily::Proportional);
        let (row_height, char_width) = ui.fonts(|fonts| {
            let code_height = fonts.row_height(&code_font);
            let header_height = fonts.row_height(&header_font);
            (
                (code_height.max(header_height) + ROW_VERTICAL_PAD).max(MIN_RESULT_ROW_HEIGHT),
                fonts.glyph_width(&code_font, '0'),
            )
        });
        let max_digits = self.max_line_number_digits.max(2);
        let gutter_width = (max_digits + 1) as f32 * char_width;
        let scroll_to_top = self.scroll_to_top;
        self.scroll_to_top = false;
        let available_height = ui.available_height().max(0.0);

        let files = &self.files;
        let folded = &self.folded;
        let rows = &self.rows;
        let root = self.result_root.as_deref();
        let mut selection = self.selection;
        let mut open_request = None;
        let mut fold_request = None;
        let mut scroll = ScrollArea::vertical()
            .id_salt("search_results")
            .auto_shrink([false, false]);
        if scroll_to_top {
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            scroll.max_height(available_height).show_rows(
                ui,
                row_height,
                rows.len(),
                |ui, range| {
                    for row_index in range {
                        let row = rows[row_index];
                        paint_result_row(
                            ui,
                            row,
                            row_index,
                            files,
                            folded,
                            root,
                            palette,
                            &code_font,
                            &header_font,
                            row_height,
                            gutter_width,
                            char_width,
                            max_digits,
                            &mut selection,
                            &mut open_request,
                            &mut fold_request,
                        );
                    }
                },
            );
        });
        self.selection = selection;
        if let Some(file_index) = fold_request {
            self.toggle_file_fold(file_index);
        }
        open_request
    }
}

impl eframe::App for UltimateSearchApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        #[cfg(feature = "perf-instrument")]
        let perf_frame_started = Instant::now();
        #[cfg(feature = "perf-instrument")]
        let perf_frame_dt_ms: f64 = {
            let dt = self.perf_last_frame.map_or(0.0, |last| {
                perf_frame_started.duration_since(last).as_secs_f64() * 1000.0
            });
            self.perf_frame_index += 1;
            self.perf_last_frame = Some(perf_frame_started);
            if self.perf_frame_index == 1 {
                crate::perf::log("first_frame", "");
            }
            dt
        };
        self.sync_theme(ctx);
        #[cfg(feature = "perf-instrument")]
        let perf_poll_started = Instant::now();
        self.poll_search();
        #[cfg(feature = "perf-instrument")]
        self.maybe_perf_cancel();
        #[cfg(feature = "perf-instrument")]
        let perf_poll_ms = perf_poll_started.elapsed().as_secs_f64() * 1000.0;

        let mut actions = ControlActions::default();
        self.render_menu_bar(ctx);
        egui::TopBottomPanel::top("search_controls")
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(self.palette.panel_bg)
                    .inner_margin(Margin::same(SPACE_3 as i8)),
            )
            .show(ctx, |ui| {
                actions = self.render_controls(ui);
            });

        // A visible ghost suggestion consumes Esc in the field widget layer;
        // otherwise Esc keeps its global cancel-search behavior.
        if self.active.is_some() && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.cancel_active();
        }
        if actions.cancel_search {
            self.cancel_active();
        }
        if actions.open_selected {
            if let Some(selection) = self.selection {
                self.open_selection(selection);
            }
        }
        if actions.start_search {
            self.start_search();
        }

        let mut open_request = None;
        #[cfg(feature = "perf-instrument")]
        let perf_render_started = Instant::now();
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(self.palette.app_bg)
                    .inner_margin(Margin::same(0)),
            )
            .show(ctx, |ui| {
                open_request = self.render_results(ui);
            });
        self.render_preferences_window(ctx);
        #[cfg(feature = "perf-instrument")]
        let perf_render_ms = perf_render_started.elapsed().as_secs_f64() * 1000.0;
        #[cfg(feature = "perf-instrument")]
        if !self.perf_first_painted && !self.rows.is_empty() {
            self.perf_first_painted = true;
            let elapsed = self
                .perf_search_start
                .map_or(0.0, |start| start.elapsed().as_secs_f64() * 1000.0);
            crate::perf::log(
                "first_result_painted",
                &format!(
                    "\"search_elapsed_ms\":{elapsed:.3},\"files\":{},\"rows\":{}",
                    self.files.len(),
                    self.rows.len()
                ),
            );
        }

        if let Some(selection) = open_request {
            self.open_selection(selection);
        }

        #[cfg(feature = "perf-instrument")]
        crate::perf::log(
            "frame",
            &format!(
                "\"frame\":{},\"dt_ms\":{perf_frame_dt_ms:.3},\"poll_ms\":{perf_poll_ms:.3},\"render_ms\":{perf_render_ms:.3},\"update_ms\":{:.3},\"messages\":{},\"files\":{},\"rows\":{},\"active\":{}",
                self.perf_frame_index,
                perf_frame_started.elapsed().as_secs_f64() * 1000.0,
                self.perf_poll_messages,
                self.files.len(),
                self.rows.len(),
                self.active.is_some()
            ),
        );

        if self.active.is_some() {
            ctx.request_repaint_after(Duration::from_millis(40));
        }

        #[cfg(feature = "perf-instrument")]
        {
            let hold_ms = crate::perf::env_u64("ULTIMATESEARCH_PERF_HOLD_MS").unwrap_or(0);
            if self.active.is_none() {
                if let Some(done_at) = self.perf_done_at {
                    if done_at.elapsed() < Duration::from_millis(hold_ms) {
                        ctx.request_repaint_after(Duration::from_millis(16));
                    } else if crate::perf::env_flag("ULTIMATESEARCH_PERF_EXIT") {
                        crate::perf::log("exit_auto", "");
                        std::process::exit(0);
                    }
                }
            }
        }
    }
}

fn preferences_window(ctx: &Context, open: &mut bool, data: &PreferenceData) -> PreferenceActions {
    let palette = data.palette;
    let mut actions = PreferenceActions::default();
    let current_theme_label = data
        .theme_choices
        .iter()
        .find(|choice| choice.selection == data.appearance_selection)
        .map_or_else(
            || "System (follow Windows)".to_owned(),
            |choice| choice.label.clone(),
        );
    let default_pos = ctx.screen_rect().center() - Vec2::new(260.0, 200.0);
    egui::Window::new("Preferences")
        .id(egui::Id::new("preferences_window"))
        .open(open)
        .collapsible(false)
        .resizable(false)
        .default_width(520.0)
        .default_pos(default_pos)
        .frame(
            egui::Frame::new()
                .fill(palette.panel_bg)
                .stroke(Stroke::new(HAIRLINE_WIDTH, palette.border))
                .corner_radius(CornerRadius::same(RADIUS_CONTAINER))
                .inner_margin(Margin::symmetric(SPACE_2 as i8, SPACE_1 as i8))
                .shadow(egui::epaint::Shadow::NONE),
        )
        .show(ctx, |ui| {
            ui.set_width(ui.available_width().max(440.0));
            preference_heading(ui, "APPEARANCE", &palette);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Theme")
                        .font(widgets::ui_font(FONT_SMALL))
                        .color(palette.muted),
                );
                egui::ComboBox::from_id_salt("appearance_theme")
                    .selected_text(
                        RichText::new(&current_theme_label)
                            .font(widgets::ui_font(FONT_UI))
                            .color(palette.text_strong),
                    )
                    .width(300.0)
                    .show_ui(ui, |ui| {
                        for choice in &data.theme_choices {
                            let selected = choice.selection == data.appearance_selection;
                            if ui.selectable_label(selected, &choice.label).clicked() {
                                actions.picked_theme = Some(choice.selection.clone());
                            }
                        }
                    });
                let reload = widgets::sized_button(
                    ui,
                    "Reload themes",
                    ButtonRole::Secondary,
                    true,
                    &palette,
                    Some("Rescan the theme folders"),
                );
                if widgets::activated(ui, &reload) {
                    actions.reload_themes = true;
                }
            });
            let theme_summary = match data.theme_count {
                0 => "No theme files available.".to_owned(),
                1 => "1 theme file available.".to_owned(),
                count => format!("{count} theme files available."),
            };
            let summary = ui.label(
                RichText::new(theme_summary)
                    .font(widgets::ui_font(FONT_SMALL))
                    .color(palette.muted),
            );
            if !data.theme_folders_text.is_empty() {
                summary.on_hover_text(format!("Theme folders:\n{}", data.theme_folders_text));
            }
            ui.add_space(SPACE_1);
            preference_divider(ui, &palette);

            preference_heading(ui, "EDITOR", &palette);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Open with")
                        .font(widgets::ui_font(FONT_SMALL))
                        .color(palette.muted),
                );
                ui.label(
                    RichText::new(&data.editor_label)
                        .font(widgets::ui_font(FONT_UI))
                        .color(palette.text_strong),
                );
            });
            ui.add_space(SPACE_1);
            ui.label(
                RichText::new("Configure [Editor] Command in UltimateSearch.ini next to the app.")
                    .font(widgets::ui_font(FONT_SMALL))
                    .color(palette.muted),
            );
            ui.add_space(SPACE_1);
            preference_divider(ui, &palette);

            preference_heading(ui, "SUGGESTION HISTORY", &palette);
            let history_summary = match data.history_count {
                0 => "No remembered values yet.".to_owned(),
                1 => "1 remembered value, stored locally.".to_owned(),
                count => format!("{count} remembered values, stored locally."),
            };
            ui.label(
                RichText::new(history_summary)
                    .font(widgets::ui_font(FONT_SMALL))
                    .color(palette.muted),
            );
            ui.add_space(SPACE_1);
            if let Some(path) = &data.history_path {
                egui::Frame::new()
                    .fill(palette.field_bg)
                    .stroke(Stroke::new(HAIRLINE_WIDTH, palette.border))
                    .corner_radius(CornerRadius::same(RADIUS_CONTROL))
                    .inner_margin(Margin::symmetric(SPACE_2 as i8, SPACE_1 as i8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            Label::new(
                                RichText::new(path)
                                    .font(FontId::monospace(FONT_SMALL))
                                    .color(palette.text),
                            )
                            .wrap()
                            .selectable(false),
                        );
                    });
            } else {
                ui.label(
                    RichText::new("History persistence is unavailable on this system.")
                        .font(widgets::ui_font(FONT_SMALL))
                        .color(palette.muted),
                );
            }
            ui.add_space(SPACE_1);
            let clear = widgets::sized_button(
                ui,
                "Clear history",
                ButtonRole::Secondary,
                data.history_count > 0,
                &palette,
                Some("Remove all remembered completion values"),
            );
            if widgets::activated(ui, &clear) {
                actions.clear_history = true;
            }
            ui.add_space(SPACE_2);
            preference_divider(ui, &palette);
            ui.add_space(SPACE_1);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let close =
                    widgets::sized_button(ui, "Close", ButtonRole::Primary, true, &palette, None);
                if widgets::activated(ui, &close) {
                    actions.close_requested = true;
                }
            });
        });
    if actions.close_requested {
        *open = false;
    }
    actions
}

fn preference_heading(ui: &mut Ui, label: &str, palette: &Palette) {
    ui.label(
        RichText::new(label)
            .font(widgets::ui_font(FONT_SMALL))
            .color(palette.muted),
    );
    ui.add_space(SPACE_1);
}

fn preference_divider(ui: &mut Ui, palette: &Palette) {
    let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), 1.0));
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(HAIRLINE_WIDTH, palette.border),
    );
}

fn live_file_glob_candidates(
    root_field: &str,
    result_root: Option<&Path>,
    extensions: &BTreeSet<String>,
    live_root_cache: &mut LiveRootCache,
    top_level_cache: &mut TopLevelCache,
    refresh: bool,
) -> Vec<String> {
    let context = live_root_cache.resolve(root_field, result_root, refresh);
    let mut live = Vec::new();
    if let Some(root) = context.effective_root.as_deref() {
        let listing = top_level_cache.listing(root, refresh);
        live.extend(suggestions::marker_globs(
            listing.files.iter().map(String::as_str),
        ));
    }
    if context.extensions_allowed {
        live.extend(suggestions::extension_glob_tokens(
            extensions.iter().map(String::as_str),
        ));
    }
    live
}

fn canonical_root(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() {
        return Err("Enter a search folder.".to_string());
    }
    let path = PathBuf::from(raw);
    let metadata = fs::metadata(&path).map_err(|err| {
        format!(
            "Search folder not found or inaccessible: {} ({err})",
            path.display()
        )
    })?;
    if !metadata.is_dir() {
        return Err(format!("Search path is not a folder: {}", path.display()));
    }
    let canonical = fs::canonicalize(&path)
        .unwrap_or_else(|_| std::path::absolute(&path).unwrap_or_else(|_| path.clone()));
    Ok(strip_verbatim_prefix(canonical))
}

fn max_digits_for_result(result: &FileSearchResult) -> usize {
    let mut digits = 2;
    for line in result.blocks.iter().flat_map(|block| block.lines.iter()) {
        digits = digits.max(decimal_digits(line.number));
    }
    digits
}

fn decimal_digits(mut value: u64) -> usize {
    let mut digits = 1;
    while value >= 10 {
        value /= 10;
        digits += 1;
    }
    digits
}

fn count_active_filters(
    file_name: &str,
    fuzzy_file_names: bool,
    include_globs: &str,
    exclude_globs: &str,
    search_hidden: bool,
    respect_gitignore: bool,
) -> usize {
    let mut count = 0;
    if !file_name.trim().is_empty() {
        count += 1;
    }
    if fuzzy_file_names {
        count += 1;
    }
    if !include_globs.trim().is_empty() {
        count += 1;
    }
    if !exclude_globs.trim().is_empty() {
        count += 1;
    }
    if search_hidden {
        count += 1;
    }
    if !respect_gitignore {
        count += 1;
    }
    count
}

fn format_count(value: u64) -> String {
    let text = value.to_string();
    let mut out = String::with_capacity(text.len() + text.len() / 3);
    let len = text.len();
    for (index, ch) in text.chars().enumerate() {
        if index > 0 && (len - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn first_column(line: &ResultLine) -> u64 {
    match line.spans.first() {
        Some(span) => line
            .text
            .get(..span.start)
            .map_or(1, |prefix| prefix.chars().count() as u64 + 1),
        None => 1,
    }
}

fn push_summary(parts: &mut Vec<SummaryPart>, tone: SummaryTone, text: impl Into<String>) {
    parts.push(SummaryPart {
        text: text.into(),
        tone,
    });
}

impl SummaryTone {
    fn color(self, palette: &Palette) -> Color32 {
        match self {
            SummaryTone::Verb => palette.text,
            SummaryTone::Label => palette.muted,
            SummaryTone::Strong => palette.text_strong,
            SummaryTone::Muted => palette.muted,
            SummaryTone::Warning => palette.warning,
        }
    }
}

fn summary_galley(
    ui: &Ui,
    parts: &[SummaryPart],
    font: &FontId,
    palette: &Palette,
    max_width: f32,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = max_width;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    for part in parts {
        job.append(
            &part.text,
            0.0,
            TextFormat {
                font_id: font.clone(),
                color: part.tone.color(palette),
                ..Default::default()
            },
        );
    }
    ui.fonts(|fonts| fonts.layout_job(job))
}

fn paint_callout(ui: &mut Ui, kind: CalloutKind, text: &str, palette: &Palette) {
    let (fill, accent, text_color) = match kind {
        CalloutKind::Warning => (palette.warning_bg, palette.warning, palette.warning),
        CalloutKind::Error => (palette.danger_bg, palette.danger, palette.danger),
        CalloutKind::Notice => (palette.notice_bg, palette.accent, palette.text),
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(HAIRLINE_WIDTH, palette.border))
        .corner_radius(CornerRadius::same(RADIUS_CONTROL))
        .inner_margin(Margin::symmetric(10, 7))
        .outer_margin(Margin {
            left: SPACE_3 as i8,
            right: SPACE_3 as i8,
            top: SPACE_2 as i8,
            bottom: 0,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (bar_rect, _) = ui.allocate_exact_size(Vec2::new(3.0, 14.0), Sense::hover());
                ui.painter()
                    .rect_filled(bar_rect, CornerRadius::same(RADIUS_BAR), accent);
                ui.add(
                    Label::new(
                        RichText::new(text)
                            .font(widgets::ui_font(FONT_UI))
                            .color(text_color),
                    )
                    .wrap()
                    .selectable(false),
                );
            });
        });
}

fn relative_path<'a>(path: &'a Path, root: Option<&Path>) -> &'a Path {
    root.and_then(|root| path.strip_prefix(root).ok())
        .filter(|relative| !relative.as_os_str().is_empty())
        .unwrap_or(path)
}

fn split_display_path(path: &Path) -> (String, String) {
    let Some(file_name) = path.file_name() else {
        return (String::new(), path.display().to_string());
    };
    let mut directories = String::new();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            directories = parent.display().to_string();
            if !directories.ends_with('\\') && !directories.ends_with('/') {
                directories.push(std::path::MAIN_SEPARATOR);
            }
        }
    }
    (directories, file_name.to_string_lossy().into_owned())
}

fn push_file_rows(
    rows: &mut Vec<RowRef>,
    file_index: usize,
    file: &FileSearchResult,
    folded: bool,
) {
    if file_index > 0 {
        rows.push(RowRef::Spacer);
    }
    rows.push(RowRef::Header(file_index));
    if folded {
        return;
    }
    for (block_index, block) in file.blocks.iter().enumerate() {
        if block_index > 0 {
            rows.push(RowRef::Gap);
        }
        for line_index in 0..block.lines.len() {
            rows.push(RowRef::Line {
                file: file_index,
                block: block_index,
                line: line_index,
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_result_row(
    ui: &mut Ui,
    row: RowRef,
    row_index: usize,
    files: &[Arc<FileSearchResult>],
    folded: &[bool],
    root: Option<&Path>,
    palette: Palette,
    code_font: &FontId,
    header_font: &FontId,
    row_height: f32,
    gutter_width: f32,
    char_width: f32,
    max_digits: usize,
    selection: &mut Option<Selection>,
    open_request: &mut Option<Selection>,
    fold_request: &mut Option<usize>,
) {
    ui.push_id(row_index, |ui| {
        let row_selection = match row {
            RowRef::Header(file) => Some(Selection::Header(file)),
            RowRef::Line { file, block, line } => Some(Selection::Line { file, block, line }),
            RowRef::Gap | RowRef::Spacer => None,
        };
        let selectable = row_selection.is_some();
        let sense = if selectable {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (rect, mut response) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), row_height), sense);
        let selected = row_selection.is_some_and(|selected| *selection == Some(selected));
        let emphasized = selected || (selectable && response.hovered());
        let center_y = rect.center().y;
        if selected {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(RADIUS_ROW), palette.selected_bg);
            let bar_rect = Rect::from_min_max(
                Pos2::new(rect.left(), rect.top() + 3.0),
                Pos2::new(rect.left() + 2.0, rect.bottom() - 3.0),
            );
            ui.painter()
                .rect_filled(bar_rect, CornerRadius::same(RADIUS_BAR), palette.accent);
        } else if selectable && response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(RADIUS_ROW), palette.hover_bg);
        }
        if let Some(selected_row) = row_selection {
            if response.clicked() {
                *selection = Some(selected_row);
                if let RowRef::Header(file_index) = row {
                    *fold_request = Some(file_index);
                }
            }
            if response.double_clicked() {
                *selection = Some(selected_row);
                *open_request = Some(selected_row);
            }
            if response.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
        }

        let mut hover_text = None;
        match row {
            RowRef::Header(file_index) => {
                if let Some(file) = files.get(file_index) {
                    let display_path = relative_path(&file.path, root);
                    let (directories, file_name) = split_display_path(display_path);
                    let is_folded = folded.get(file_index).copied().unwrap_or(false);
                    hover_text = Some(format!(
                        "{}\nClick to {} · Double-click to open",
                        file.path.display(),
                        if is_folded { "expand" } else { "collapse" }
                    ));

                    let count_text = if file.matched_lines == 1 {
                        "1 matching line".to_string()
                    } else {
                        format!("{} matching lines", format_count(file.matched_lines as u64))
                    };
                    let count_galley = widgets::truncated_galley(
                        ui,
                        &count_text,
                        &widgets::ui_font(FONT_SMALL),
                        palette.muted,
                        f32::INFINITY,
                    );
                    let count_x = rect.right() - RESULT_SIDE_PAD - count_galley.size().x;
                    let count_pos = Pos2::new(count_x, center_y - count_galley.size().y * 0.5);
                    ui.painter().galley(count_pos, count_galley, palette.muted);

                    let chevron_color = if emphasized {
                        palette.text
                    } else {
                        palette.muted
                    };
                    widgets::disclosure_chevron(
                        ui,
                        Pos2::new(
                            rect.left() + RESULT_SIDE_PAD + DISCLOSURE_SLOT * 0.5,
                            center_y,
                        ),
                        !is_folded,
                        chevron_color,
                    );
                    let path_left =
                        rect.left() + RESULT_SIDE_PAD + DISCLOSURE_SLOT + DISCLOSURE_GAP;
                    let path_width = (count_x - HEADER_COUNT_GAP - path_left).max(0.0);
                    let mut job = egui::text::LayoutJob::default();
                    job.wrap.max_width = path_width;
                    job.wrap.max_rows = 1;
                    job.wrap.break_anywhere = true;
                    job.wrap.overflow_character = Some('…');
                    if !directories.is_empty() {
                        job.append(
                            &directories,
                            0.0,
                            TextFormat {
                                font_id: header_font.clone(),
                                color: if selected {
                                    palette.muted
                                } else {
                                    palette.header_dir
                                },
                                ..Default::default()
                            },
                        );
                    }
                    job.append(
                        &file_name,
                        0.0,
                        TextFormat {
                            font_id: header_font.clone(),
                            color: palette.header_file,
                            ..Default::default()
                        },
                    );
                    let path_galley = ui.fonts(|fonts| fonts.layout_job(job));
                    let path_pos = Pos2::new(path_left, center_y - path_galley.size().y * 0.5);
                    ui.painter()
                        .galley(path_pos, path_galley, palette.header_file);
                    response.widget_info(|| {
                        WidgetInfo::labeled(
                            WidgetType::CollapsingHeader,
                            true,
                            format!("{}, {count_text}", display_path.display()),
                        )
                    });
                }
            }
            RowRef::Line { file, block, line } => {
                if let Some(file) = files.get(file) {
                    if let Some(block) = file.blocks.get(block) {
                        if let Some(line) = block.lines.get(line) {
                            let gutter_right =
                                rect.left() + RESULT_SIDE_PAD + max_digits as f32 * char_width;
                            let number_color = if line.is_match || emphasized {
                                palette.muted
                            } else {
                                palette.gutter
                            };
                            ui.painter().text(
                                Pos2::new(gutter_right, center_y),
                                Align2::RIGHT_CENTER,
                                line.number.to_string(),
                                code_font.clone(),
                                number_color,
                            );
                            if line.is_match {
                                ui.painter().text(
                                    Pos2::new(gutter_right, center_y),
                                    Align2::LEFT_CENTER,
                                    ":",
                                    code_font.clone(),
                                    number_color,
                                );
                            }

                            let (display, spans) = expand_tabs(&line.text, &line.spans, 4);
                            let text_color = if line.is_match {
                                palette.text
                            } else {
                                palette.context_text
                            };
                            let job = code_layout_job(
                                &display,
                                &spans,
                                code_font,
                                text_color,
                                palette.match_fg,
                                palette.match_bg,
                            );
                            let galley = ui.fonts(|fonts| fonts.layout_job(job));
                            let text_pos = Pos2::new(
                                rect.left() + RESULT_SIDE_PAD + gutter_width + GUTTER_TEXT_GAP,
                                center_y - galley.size().y * 0.5,
                            );
                            ui.painter().galley(text_pos, galley, text_color);
                        }
                    }
                }
            }
            RowRef::Gap => {
                let gutter_right = rect.left() + RESULT_SIDE_PAD + max_digits as f32 * char_width;
                ui.painter().text(
                    Pos2::new(gutter_right, center_y),
                    Align2::RIGHT_CENTER,
                    "…",
                    code_font.clone(),
                    palette.gap,
                );
            }
            RowRef::Spacer => {}
        }

        if let Some(text) = hover_text {
            response = response.on_hover_text(text);
        }
        let _ = response;
    });
}

fn expand_tabs(
    text: &str,
    spans: &[std::ops::Range<usize>],
    tab_width: usize,
) -> (String, Vec<std::ops::Range<usize>>) {
    let mut out = String::with_capacity(text.len());
    let mut map = vec![0usize; text.len() + 1];
    let mut column = 0usize;
    for (index, ch) in text.char_indices() {
        map[index] = out.len();
        match ch {
            '\t' => {
                let spaces = tab_width - (column % tab_width);
                for _ in 0..spaces {
                    out.push(' ');
                }
                column += spaces;
            }
            '\r' => {
                out.push(' ');
                column += 1;
            }
            _ => {
                out.push(ch);
                column += 1;
            }
        }
        map[index + ch.len_utf8()] = out.len();
    }
    map[text.len()] = out.len();

    let mut mapped = Vec::with_capacity(spans.len());
    for span in spans {
        let start = *map.get(span.start).unwrap_or(&out.len());
        let end = *map.get(span.end).unwrap_or(&out.len());
        if start < end {
            mapped.push(start..end);
        }
    }
    (out, mapped)
}

fn code_layout_job(
    display: &str,
    spans: &[std::ops::Range<usize>],
    code_font: &FontId,
    text_color: Color32,
    match_color: Color32,
    highlight_bg: Color32,
) -> egui::text::LayoutJob {
    if spans.is_empty() {
        return egui::text::LayoutJob::simple_singleline(
            display.to_string(),
            code_font.clone(),
            text_color,
        );
    }

    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    let plain = egui::TextFormat {
        font_id: code_font.clone(),
        color: text_color,
        ..Default::default()
    };
    let hit = egui::TextFormat {
        font_id: code_font.clone(),
        color: match_color,
        background: highlight_bg,
        ..Default::default()
    };

    let mut cursor = 0usize;
    for span in spans {
        let start = span.start.min(display.len());
        let end = span.end.min(display.len());
        if start < cursor
            || start >= end
            || !display.is_char_boundary(start)
            || !display.is_char_boundary(end)
        {
            continue;
        }
        if start > cursor {
            job.append(&display[cursor..start], 0.0, plain.clone());
        }
        job.append(&display[start..end], 0.0, hit.clone());
        cursor = end;
    }
    if cursor < display.len() {
        job.append(&display[cursor..], 0.0, plain);
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_expansion_remaps_match_spans() {
        let spans: Vec<_> = std::iter::once(1..7).collect();
        let (display, mapped) = expand_tabs("\tneedle", &spans, 4);
        assert_eq!(display, "    needle");
        assert_eq!(mapped, vec![4..10]);

        let spans: Vec<_> = std::iter::once(3..9).collect();
        let (display, mapped) = expand_tabs("ab\tneedle", &spans, 4);
        assert_eq!(display, "ab  needle");
        assert_eq!(mapped, vec![4..10]);
    }

    #[test]
    fn counts_are_grouped_and_digits_are_counted() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1000), "1,000");
        assert_eq!(format_count(12_345_678), "12,345,678");
        assert_eq!(decimal_digits(0), 1);
        assert_eq!(decimal_digits(9), 1);
        assert_eq!(decimal_digits(10), 2);
        assert_eq!(decimal_digits(1_000_000), 7);
    }

    #[test]
    fn active_filter_count_ignores_whitespace_and_defaults() {
        assert_eq!(count_active_filters("", false, "", "", false, true), 0);
        assert_eq!(count_active_filters("   ", false, "  ", "", false, true), 0);
        assert_eq!(
            count_active_filters("*.rs", true, "*.toml", "target", true, false),
            6
        );
        assert_eq!(count_active_filters("", true, "", "target", false, true), 2);
    }

    #[test]
    fn relative_paths_split_directories_and_file_name() {
        let root = Path::new("fixture");
        let file = root.join("docs").join("guide.md");
        let relative = relative_path(&file, Some(root));
        let (directories, file_name) = split_display_path(relative);
        assert_eq!(file_name, "guide.md");
        assert_eq!(directories, format!("docs{}", std::path::MAIN_SEPARATOR));
        assert_eq!(relative_path(&file, None), file.as_path());
    }

    #[test]
    fn preferences_window_fits_the_minimum_window_size() {
        let ctx = egui::Context::default();
        theme::configure(&ctx);
        let mut open = true;
        let data = PreferenceData {
            palette: Palette::for_dark(true),
            editor_label: "Sublime Text".to_owned(),
            history_path: Some(
                r"C:\Users\Example\AppData\Local\UltimateSearch\UltimateSearch.history.ini"
                    .to_owned(),
            ),
            history_count: 12,
            appearance_selection: ThemeSelection::System,
            theme_choices: themes::theme_choices(&[]),
            theme_count: 0,
            theme_folders_text:
                "C:\\themes\nC:\\Users\\Example\\AppData\\Local\\UltimateSearch\\themes".to_owned(),
        };
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(780.0, 480.0));
        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        for _ in 0..3 {
            let _ = ctx.run(input.clone(), |ctx| {
                let _ = preferences_window(ctx, &mut open, &data);
            });
        }
        let rect = ctx
            .memory(|memory| memory.area_rect(egui::Id::new("preferences_window")))
            .expect("preferences window should have an area");
        assert!(
            rect.top() >= screen.top() && rect.bottom() <= screen.bottom(),
            "preferences window height must fit 780x480: {rect:?} outside {screen:?}"
        );
        assert!(
            rect.left() >= screen.left() && rect.right() <= screen.right(),
            "preferences window width must fit 780x480: {rect:?} outside {screen:?}"
        );
    }

    #[test]
    fn folding_hides_file_content_rows_but_keeps_the_header() {
        let line = |number| ResultLine {
            number,
            text: "needle".to_string(),
            is_match: true,
            spans: Vec::new(),
        };
        let file = FileSearchResult {
            path: PathBuf::from("src/lib.rs"),
            matched_lines: 2,
            blocks: vec![
                rg_search_core::ContextBlock {
                    lines: vec![line(1)],
                },
                rg_search_core::ContextBlock {
                    lines: vec![line(3)],
                },
            ],
            binary: false,
        };

        let mut rows = Vec::new();
        push_file_rows(&mut rows, 1, &file, true);
        assert_eq!(rows, vec![RowRef::Spacer, RowRef::Header(1)]);

        let mut rows = Vec::new();
        push_file_rows(&mut rows, 1, &file, false);
        assert_eq!(
            rows,
            vec![
                RowRef::Spacer,
                RowRef::Header(1),
                RowRef::Line {
                    file: 1,
                    block: 0,
                    line: 0,
                },
                RowRef::Gap,
                RowRef::Line {
                    file: 1,
                    block: 1,
                    line: 0,
                },
            ]
        );
    }
}

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, Context, CornerRadius, CursorIcon, EventFilter, FontFamily,
    FontId, Id, Key, Label, Layout, Margin, Pos2, Rect, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, TextFormat, Theme, Ui, Vec2, WidgetInfo, WidgetType,
};
use rg_search_core::{
    CaseMode, ContentOptions, FileCache, FileSearchResult, MatchMode, ResultLine, SearchControl,
    SearchOptions, SearchPlan, SearchSummary,
};

use crate::file_pane::*;
use crate::fileops::{self, ConflictChoice, FileOpKind, OperationEvent, OperationPlan};
use crate::open::{open_with_default, ResolvedEditor};
use crate::settings::{strip_quotes, Startup};
use crate::suggestions::{
    self, DirectoryCache, History, HistoryField, LiveRootCache, TopLevelCache,
};
use crate::theme::{
    self, Palette, CHIP_HEIGHT, CONTROL_HEIGHT, FONT_CODE, FONT_HEADER, FONT_SMALL, FONT_SUMMARY,
    FONT_TITLE, FONT_UI, HAIRLINE_WIDTH, KEY_CAP_HEIGHT, RADIUS_BAR, RADIUS_CONTAINER,
    RADIUS_CONTROL, RADIUS_ROW, SPACE_1, SPACE_2, SPACE_3, SPACE_4, SUMMARY_HEIGHT,
};
use crate::themes::{self, ResolvedTheme, ThemeChoice, ThemeFile, ThemeSelection};
use crate::wake::Wakeup;
use crate::widgets::{self, ButtonRole, FieldCompletionState};

const MAX_MESSAGES_PER_FRAME: usize = 512;
/// Idle refresh cadence for the animated progress indicator (~30 Hz). Worker
/// wakeups and user input still trigger earlier frames when needed.
const PROGRESS_REPAINT_INTERVAL: Duration = Duration::from_millis(33);
/// Extra display columns laid out beyond the viewport to absorb glyph-width
/// variation without making layout cost depend on the full line length.
const RESULT_LINE_TRIM_OVERSHOOT: usize = 8;
/// Upper bound on cached result-line galleys. Entries are evicted in insertion
/// order so memory stays proportional to the visible working set, not to the
/// number or length of lines in the result set.
const RESULT_LINE_CACHE_LIMIT: usize = 256;
/// Destination fold-out animation durations.
const DESTINATION_OPEN_SECONDS: f32 = 0.20;
const DESTINATION_CLOSE_SECONDS: f32 = 0.14;
/// Width of the discovery chevron reserved on the source summary row while the
/// source is showing search results.
const SOURCE_SUMMARY_CHEVRON_INSET: f32 = 28.0;

const LABEL_COL_WIDTH: f32 = 64.0;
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
const FILTER_PANEL_HEIGHT: f32 = SPACE_3 * 2.0 + CONTROL_HEIGHT + CHIP_HEIGHT + SPACE_2;

fn results_list_id() -> Id {
    Id::new("ripsaw_results_list")
}

fn browse_list_id() -> Id {
    PaneId::Source.list_focus_id()
}

fn destination_list_id() -> Id {
    PaneId::Destination.list_focus_id()
}

/// A text field the app can focus on behalf of a shortcut or a list handoff.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FocusField {
    FileName,
    Find,
    In,
    DestinationPath,
    Include,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct FocusRequest {
    field: FocusField,
    placement: FocusPlacement,
}

impl FocusRequest {
    fn new(field: FocusField, placement: FocusPlacement) -> Self {
        Self { field, placement }
    }
}

/// The major keyboard zones used by F6 and by dialogs to keep background keys
/// from firing.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum FocusRegion {
    #[default]
    None,
    FileName,
    Find,
    In,
    DestinationPath,
    Filters,
    List,
    DestinationList,
}

#[derive(Default)]
struct ControlActions {
    start_search: bool,
    cancel_search: bool,
    open_selected: bool,
    /// Commit the edited In path while browsing (Enter or focus loss).
    commit_root: bool,
    /// A folder was chosen from the Browse dialog.
    root_picked: bool,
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
    focus_initial: bool,
}

#[derive(Default)]
struct PreferenceActions {
    picked_theme: Option<ThemeSelection>,
    reload_themes: bool,
    clear_history: bool,
    close_requested: bool,
    open_shortcuts: bool,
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
    wake: Wakeup,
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

impl RowRef {
    fn selection(self) -> Option<Selection> {
        match self {
            RowRef::Header(file) => Some(Selection::Header(file)),
            RowRef::Line { file, block, line } => Some(Selection::Line { file, block, line }),
            RowRef::Gap | RowRef::Spacer => None,
        }
    }

    fn is_selectable(self) -> bool {
        self.selection().is_some()
    }
}

fn first_selectable_row(rows: &[RowRef]) -> Option<usize> {
    rows.iter().position(|row| row.is_selectable())
}

fn last_selectable_row(rows: &[RowRef]) -> Option<usize> {
    rows.iter().rposition(|row| row.is_selectable())
}

fn next_selectable_row(rows: &[RowRef], from: usize) -> Option<usize> {
    rows.iter()
        .enumerate()
        .skip(from.saturating_add(1))
        .find_map(|(index, row)| row.is_selectable().then_some(index))
}

fn previous_selectable_row(rows: &[RowRef], from: usize) -> Option<usize> {
    rows[..from.min(rows.len())]
        .iter()
        .rposition(|row| row.is_selectable())
}

fn step_selectable_row(rows: &[RowRef], from: usize, steps: usize, forward: bool) -> usize {
    let mut current = from;
    for _ in 0..steps {
        let next = if forward {
            next_selectable_row(rows, current)
        } else {
            previous_selectable_row(rows, current)
        };
        match next {
            Some(index) => current = index,
            None => break,
        }
    }
    current
}

/// Identity and style inputs for one rendered result line. The text/span
/// addresses identify immutable line content for as long as its result is
/// retained; [`ResultLineCache`] is cleared whenever results are replaced.
#[derive(Clone, PartialEq, Eq, Hash)]
struct LineLayoutKey {
    text_addr: usize,
    text_len: usize,
    spans_addr: usize,
    spans_len: usize,
    font_size_bits: u32,
    font_family: FontFamily,
    text_color: Color32,
    match_color: Color32,
    match_bg: Color32,
    max_columns: usize,
}

impl LineLayoutKey {
    fn new(
        line: &ResultLine,
        font: &FontId,
        text_color: Color32,
        match_color: Color32,
        match_bg: Color32,
        max_columns: usize,
    ) -> Self {
        Self {
            text_addr: line.text.as_ptr() as usize,
            text_len: line.text.len(),
            spans_addr: if line.spans.is_empty() {
                0
            } else {
                line.spans.as_ptr() as usize
            },
            spans_len: line.spans.len(),
            font_size_bits: font.size.to_bits(),
            font_family: font.family.clone(),
            text_color,
            match_color,
            match_bg,
            max_columns,
        }
    }
}

/// Bounded FIFO cache of viewport-sized result-line galleys. The key includes
/// the line content identity, font, palette colors, and viewport budget.
struct ResultLineCache {
    entries: HashMap<LineLayoutKey, Arc<egui::Galley>>,
    order: VecDeque<LineLayoutKey>,
}

impl ResultLineCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn galley(
        &mut self,
        key: LineLayoutKey,
        build: impl FnOnce() -> Arc<egui::Galley>,
    ) -> Arc<egui::Galley> {
        if let Some(galley) = self.entries.get(&key) {
            return galley.clone();
        }
        let galley = build();
        if self.entries.len() >= RESULT_LINE_CACHE_LIMIT {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, galley.clone());
        galley
    }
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

/// Everything the search-result empty state needs for one state. The hints are
/// static because each state has a fixed, small set of next actions.
struct SearchEmptyState {
    title: String,
    detail: String,
    hints: &'static [(&'static str, &'static str)],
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

struct FileOpDialogState {
    kind: FileOpKind,
    sources: Vec<PathBuf>,
    destination: PathBuf,
    focus_default: bool,
}

struct ConflictDialogState {
    kind: FileOpKind,
    sources: Vec<PathBuf>,
    destination: PathBuf,
    conflicts: Vec<fileops::Conflict>,
    index: usize,
    decisions: HashMap<PathBuf, ConflictChoice>,
    apply_all: bool,
    focus_default: bool,
}

struct RunningFileOp {
    receiver: Receiver<OperationEvent>,
    cancel: Arc<AtomicBool>,
    kind: FileOpKind,
    destination: PathBuf,
    progress: fileops::OperationProgress,
    focus_cancel: bool,
}

struct PlanningFileOp {
    receiver: Receiver<Result<(fileops::Validation, Vec<fileops::Conflict>), String>>,
    kind: FileOpKind,
    destination: PathBuf,
    focus_cancel: bool,
}

pub struct RipSawApp {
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
    exclude_binary: bool,
    context_lines: usize,
    /// Source shows Browse when false and search results when true.
    browse_mode: bool,

    /// Source is the original Browse pane. When a search is running it shows
    /// search results instead; its Browse state is preserved underneath.
    source: FilePane,
    /// Fold-out Destination pane with independent folder/history/sort/selection.
    destination: FilePane,
    destination_open: bool,
    /// Linear 0..1 fold-out progress. Eased when computing pane geometry.
    destination_anim: f32,
    active_pane: PaneId,
    /// Last focused widget ID, used to tell a real focus change from a pane
    /// click that has not moved keyboard focus yet.
    last_focus_id: Option<Id>,
    /// List focus requests made in response to Tab/Ctrl+Tab are applied after
    /// rendering so egui's same-frame focus traversal cannot undo them.
    deferred_list_focus: Option<Id>,
    file_op_dialog: Option<FileOpDialogState>,
    conflict_dialog: Option<ConflictDialogState>,
    planning_file_op: Option<PlanningFileOp>,
    file_op_running: Option<RunningFileOp>,
    file_op_return_focus: Option<Id>,
    file_op_errors: Vec<String>,
    window_focused: bool,
    /// UI context cloned into worker threads so they can wake the UI.
    ctx: Context,

    files: Vec<Arc<FileSearchResult>>,
    folded: Vec<bool>,
    rows: Vec<RowRef>,
    result_root: Option<PathBuf>,
    max_line_number_digits: usize,
    selection: Option<Selection>,
    /// Row index of `selection` in `rows`, kept in sync so keyboard movement
    /// does not have to scan the whole result set on every keypress.
    selection_row: Option<usize>,
    cache: Arc<FileCache>,
    result_line_cache: ResultLineCache,
    active: Option<ActiveSearch>,
    last_summary: Option<SearchSummary>,
    last_query: Option<QueryDesc>,
    error: Option<String>,
    notice: Option<String>,
    settings_warning: Option<String>,
    scroll_to_top: bool,
    focus_request: Option<FocusRequest>,
    focus_region: FocusRegion,
    /// Focus to restore once a modal layer has fully cleared. A closing modal
    /// still blocks background widgets for one frame, so restoring immediately
    /// would be undone by that frame's focus handling.
    focus_restore_pending: Option<Id>,
    filters_open: bool,
    preferences_open: bool,
    preferences_return_focus: Option<Id>,
    preferences_focus_pending: bool,
    shortcuts_open: bool,
    shortcuts_return_focus: Option<Id>,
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

impl RipSawApp {
    pub fn new(cc: &eframe::CreationContext<'_>, startup: Startup) -> Self {
        #[cfg(feature = "perf-instrument")]
        let perf_new_started = Instant::now();
        #[cfg(feature = "perf-instrument")]
        crate::perf::log("app_new_start", "");
        theme::configure(&cc.egui_ctx);
        let appearance_path = themes::default_appearance_path();
        let mut appearance_selection = themes::load_default_selection();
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
        let history = suggestions::default_history();

        let mut app = RipSawApp {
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
            exclude_binary: true,
            context_lines: 2,
            browse_mode: true,
            source: FilePane::new(PaneId::Source),
            destination: FilePane::new(PaneId::Destination),
            destination_open: false,
            destination_anim: 0.0,
            active_pane: PaneId::Source,
            last_focus_id: None,
            deferred_list_focus: None,
            file_op_dialog: None,
            conflict_dialog: None,
            planning_file_op: None,
            file_op_running: None,
            file_op_return_focus: None,
            file_op_errors: Vec::new(),
            window_focused: true,
            ctx: cc.egui_ctx.clone(),
            files: Vec::new(),
            folded: Vec::new(),
            rows: Vec::new(),
            result_root: None,
            max_line_number_digits: 2,
            selection: None,
            selection_row: None,
            cache: Arc::new(FileCache::new(50_000)),
            result_line_cache: ResultLineCache::new(),
            active: None,
            last_summary: None,
            last_query: None,
            error: None,
            notice: None,
            settings_warning: startup.warning,
            scroll_to_top: false,
            focus_request: Some(FocusRequest::new(
                FocusField::FileName,
                FocusPlacement::Keep,
            )),
            focus_region: FocusRegion::FileName,
            focus_restore_pending: None,
            filters_open,
            preferences_open: false,
            preferences_return_focus: None,
            preferences_focus_pending: false,
            shortcuts_open: false,
            shortcuts_return_focus: None,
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
        if app.browse_mode {
            app.initialize_browse();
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

    fn request_input_focus(&mut self, field: FocusField, placement: FocusPlacement) {
        self.focus_request = Some(FocusRequest::new(field, placement));
        self.focus_restore_pending = None;
        self.deferred_list_focus = None;
        match field {
            FocusField::DestinationPath => self.destination.focus_pending = false,
            _ => self.source.focus_pending = false,
        }
    }

    /// Apply a pending focus request once the target field has rendered.
    fn apply_focus_request(
        &mut self,
        ui: &Ui,
        response: &egui::Response,
        field: FocusField,
        value_chars: usize,
    ) {
        let Some(request) = self.focus_request else {
            return;
        };
        if request.field != field {
            return;
        }
        response.request_focus();
        match request.placement {
            FocusPlacement::Keep => {}
            FocusPlacement::SelectAll => {
                widgets::select_all_text(ui, response.id, value_chars);
            }
            FocusPlacement::CaretEnd => {
                widgets::caret_to_end(ui, response.id, value_chars);
            }
        }
        self.focus_request = None;
    }

    fn has_visible_list(&self) -> bool {
        if self.browse_mode {
            !self.source.entries.is_empty()
        } else {
            !self.rows.is_empty()
        }
    }

    /// Hand focus from Find/In to the Source table that is currently visible.
    fn focus_visible_list(&mut self, ctx: &Context) {
        if self.shortcuts_open || self.preferences_open {
            return;
        }
        if self.browse_mode {
            if !self.source.entries.is_empty() {
                self.focus_restore_pending = None;
                self.source.focus_pending = true;
                ctx.memory_mut(|memory| memory.request_focus(browse_list_id()));
            }
        } else if !self.rows.is_empty() {
            self.focus_restore_pending = None;
            ctx.memory_mut(|memory| memory.request_focus(results_list_id()));
        }
    }

    fn current_focus_region(&self, ctx: &Context) -> FocusRegion {
        if let Some(id) = ctx.memory(|memory| memory.focused()) {
            if id == widgets::text_field_id("find") {
                return FocusRegion::Find;
            }
            if id == widgets::text_field_id("root") {
                return FocusRegion::In;
            }
            if id == widgets::text_field_id("dest_path") {
                return FocusRegion::DestinationPath;
            }
            if id == widgets::text_field_id("file_name") {
                return FocusRegion::FileName;
            }
            if id == widgets::text_field_id("include") || id == widgets::text_field_id("exclude") {
                return FocusRegion::Filters;
            }
            if id == destination_list_id() {
                return FocusRegion::DestinationList;
            }
            if id == results_list_id() || id == browse_list_id() {
                return FocusRegion::List;
            }
        }
        self.focus_region
    }

    fn focus_zone(&mut self, _ctx: &Context, region: FocusRegion) {
        match region {
            FocusRegion::FileName => {
                self.request_input_focus(FocusField::FileName, FocusPlacement::Keep);
            }
            FocusRegion::Find => {
                self.request_input_focus(FocusField::Find, FocusPlacement::Keep);
            }
            FocusRegion::In => {
                self.request_input_focus(FocusField::In, FocusPlacement::Keep);
            }
            FocusRegion::DestinationPath => {
                if self.destination_open {
                    self.request_input_focus(FocusField::DestinationPath, FocusPlacement::Keep);
                }
            }
            FocusRegion::Filters => {
                self.filters_open = true;
                self.request_input_focus(FocusField::Include, FocusPlacement::Keep);
            }
            FocusRegion::List => {
                if self.browse_mode {
                    if !self.source.entries.is_empty() {
                        self.focus_restore_pending = None;
                        self.source.focus_pending = true;
                        self.deferred_list_focus = Some(browse_list_id());
                    }
                } else if !self.rows.is_empty() {
                    self.focus_restore_pending = None;
                    self.deferred_list_focus = Some(results_list_id());
                }
            }
            FocusRegion::DestinationList => {
                if self.destination_open {
                    if self.destination.entries.is_empty() {
                        self.request_input_focus(FocusField::DestinationPath, FocusPlacement::Keep);
                    } else {
                        self.destination.focus_pending = true;
                        self.deferred_list_focus = Some(destination_list_id());
                    }
                }
            }
            FocusRegion::None => {}
        }
    }

    fn cycle_focus(&mut self, ctx: &Context, backward: bool) {
        let current = self.current_focus_region(ctx);
        let mut zones = vec![FocusRegion::FileName, FocusRegion::Find, FocusRegion::In];
        if self.destination_open {
            zones.push(FocusRegion::DestinationPath);
        }
        if self.filters_open {
            zones.push(FocusRegion::Filters);
        }
        if self.has_visible_list() {
            zones.push(FocusRegion::List);
        }
        if self.destination_open {
            zones.push(FocusRegion::DestinationList);
        }
        let target = if let Some(index) = zones.iter().position(|zone| *zone == current) {
            if backward {
                zones[(index + zones.len() - 1) % zones.len()]
            } else {
                zones[(index + 1) % zones.len()]
            }
        } else if backward {
            *zones.last().unwrap_or(&FocusRegion::FileName)
        } else {
            zones[0]
        };
        self.focus_zone(ctx, target);
    }

    fn open_preferences(&mut self, ctx: &Context) {
        if self.preferences_open {
            return;
        }
        self.focus_restore_pending = None;
        self.preferences_return_focus = ctx.memory(|memory| memory.focused());
        self.preferences_open = true;
        self.preferences_focus_pending = true;
    }

    fn restore_focus_id(&mut self, ctx: &Context, id: Option<Id>) {
        let Some(id) = id else {
            return;
        };
        if ctx.memory(|memory| memory.top_modal_layer()).is_some() {
            self.focus_restore_pending = Some(id);
            return;
        }
        if id == browse_list_id() {
            if self.source.entries.is_empty() {
                self.request_input_focus(FocusField::In, FocusPlacement::Keep);
            } else {
                self.source.focus_pending = true;
                ctx.memory_mut(|memory| memory.request_focus(id));
            }
        } else if id == destination_list_id() {
            if !self.destination_open {
                self.focus_source_pane(ctx);
            } else if self.destination.entries.is_empty() {
                self.request_input_focus(FocusField::DestinationPath, FocusPlacement::Keep);
            } else {
                self.destination.focus_pending = true;
                ctx.memory_mut(|memory| memory.request_focus(id));
            }
        } else if id == widgets::text_field_id("dest_path") {
            self.request_input_focus(FocusField::DestinationPath, FocusPlacement::Keep);
        } else if id == results_list_id() {
            if self.rows.is_empty() {
                self.request_input_focus(FocusField::Find, FocusPlacement::Keep);
            } else {
                ctx.memory_mut(|memory| memory.request_focus(id));
            }
        } else {
            ctx.memory_mut(|memory| memory.request_focus(id));
        }
    }

    fn restore_preferences_return_focus(&mut self, ctx: &Context) {
        let id = self.preferences_return_focus.take();
        self.restore_focus_id(ctx, id);
    }

    fn restore_shortcuts_return_focus(&mut self, ctx: &Context) {
        let id = self.shortcuts_return_focus.take();
        self.restore_focus_id(ctx, id);
    }

    fn apply_pending_focus_restore(&mut self, ctx: &Context) {
        let Some(id) = self.focus_restore_pending else {
            return;
        };
        if ctx.memory(|memory| memory.top_modal_layer()).is_some() {
            return;
        }
        self.focus_restore_pending = None;
        self.restore_focus_id(ctx, Some(id));
    }

    fn close_preferences(&mut self, ctx: &Context) {
        if !self.preferences_open {
            return;
        }
        self.preferences_open = false;
        self.preferences_focus_pending = false;
        self.restore_preferences_return_focus(ctx);
    }

    fn toggle_filters_from_keyboard(&mut self, ctx: &Context) {
        if self.filters_open && self.current_focus_region(ctx) == FocusRegion::Filters {
            self.filters_open = false;
            self.request_input_focus(FocusField::Find, FocusPlacement::Keep);
        } else {
            self.filters_open = true;
            self.request_input_focus(FocusField::Include, FocusPlacement::SelectAll);
        }
    }

    fn handle_global_shortcuts(&mut self, ctx: &Context) {
        if self.file_op_dialog.is_some()
            || self.conflict_dialog.is_some()
            || self.planning_file_op.is_some()
            || self.file_op_running.is_some()
        {
            let escape =
                ctx.input(|input| input.modifiers.is_none() && input.key_pressed(Key::Escape));
            if escape {
                if let Some(running) = &self.file_op_running {
                    running
                        .cancel
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                } else if let Some(planning) = self.planning_file_op.take() {
                    self.notice = Some(format!("{} cancelled.", planning.kind.verb()));
                    self.file_op_errors.clear();
                    self.restore_file_op_focus(ctx);
                } else if let Some(dialog) = self.conflict_dialog.take() {
                    self.notice = Some(format!("{} cancelled.", dialog.kind.verb()));
                    self.file_op_errors.clear();
                    self.restore_file_op_focus(ctx);
                } else if let Some(dialog) = self.file_op_dialog.take() {
                    self.notice = Some(format!("{} cancelled.", dialog.kind.verb()));
                    self.restore_file_op_focus(ctx);
                }
                ctx.input_mut(|input| {
                    input.consume_key(egui::Modifiers::NONE, Key::Escape);
                });
            }
            return;
        }
        if self.shortcuts_open {
            if ctx.input(|input| input.modifiers.is_none() && input.key_pressed(Key::F1)) {
                self.shortcuts_open = false;
                self.restore_shortcuts_return_focus(ctx);
            }
            return;
        }
        if self.preferences_open {
            let popup_open = ctx.memory(|memory| memory.any_popup_open());
            let close = ctx
                .input(|input| input.modifiers.is_none() && input.key_pressed(Key::Escape))
                && !popup_open;
            if close {
                self.close_preferences(ctx);
                ctx.input_mut(|input| {
                    input.consume_key(egui::Modifiers::NONE, Key::Escape);
                });
                return;
            }
            let open_shortcuts = !popup_open
                && ctx.input(|input| input.modifiers.is_none() && input.key_pressed(Key::F1));
            if open_shortcuts {
                self.focus_restore_pending = None;
                self.shortcuts_return_focus = ctx.memory(|memory| memory.focused());
                self.shortcuts_open = true;
            }
            return;
        }

        self.handle_copy_shortcut(ctx);

        let (
            f1,
            f5,
            f6,
            ctrl_r,
            ctrl_tab,
            ctrl_shift_tab,
            ctrl_right,
            ctrl_left,
            ctrl_shift_l,
            ctrl_shift_f,
            ctrl_f,
            ctrl_l,
            ctrl_comma,
            ctrl_1,
            ctrl_2,
            ctrl_3,
        ) = ctx.input(|input| {
            let command = input.modifiers.command || input.modifiers.ctrl;
            let shift = input.modifiers.shift;
            let alt = input.modifiers.alt;
            let plain = input.modifiers.is_none();
            let command_only = command && !shift && !alt;
            (
                plain && input.key_pressed(Key::F1),
                plain && input.key_pressed(Key::F5),
                plain && input.key_pressed(Key::F6),
                command_only && input.key_pressed(Key::R),
                command && !shift && !alt && input.key_pressed(Key::Tab),
                command && shift && !alt && input.key_pressed(Key::Tab),
                command_only && input.key_pressed(Key::ArrowRight),
                command_only && input.key_pressed(Key::ArrowLeft),
                command && shift && !alt && input.key_pressed(Key::L),
                command && shift && !alt && input.key_pressed(Key::F),
                command_only && input.key_pressed(Key::F),
                command_only && input.key_pressed(Key::L),
                command_only && input.key_pressed(Key::Comma),
                command_only && input.key_pressed(Key::Num1),
                command_only && input.key_pressed(Key::Num2),
                command_only && input.key_pressed(Key::Num3),
            )
        });

        if f1 {
            self.focus_restore_pending = None;
            self.shortcuts_return_focus = ctx.memory(|memory| memory.focused());
            self.shortcuts_open = true;
            return;
        }
        if ctrl_comma {
            self.open_preferences(ctx);
            return;
        }
        if ctrl_shift_f {
            self.toggle_filters_from_keyboard(ctx);
            return;
        }
        if ctrl_shift_l {
            self.focus_destination_path(ctx);
            return;
        }
        if ctrl_right {
            self.open_or_focus_destination(ctx);
            return;
        }
        if ctrl_left {
            self.close_destination(ctx);
            return;
        }
        if ctrl_f {
            self.request_input_focus(FocusField::Find, FocusPlacement::SelectAll);
            return;
        }
        if ctrl_l {
            self.request_input_focus(FocusField::In, FocusPlacement::SelectAll);
            return;
        }
        if ctrl_r {
            self.refresh_active_pane();
            return;
        }
        if ctrl_tab || ctrl_shift_tab {
            let modifiers = if ctrl_shift_tab {
                egui::Modifiers {
                    ctrl: true,
                    command: true,
                    shift: true,
                    ..Default::default()
                }
            } else {
                egui::Modifiers {
                    ctrl: true,
                    command: true,
                    ..Default::default()
                }
            };
            ctx.input_mut(|input| {
                input.consume_key(modifiers, Key::Tab);
            });
            self.cycle_focus(ctx, ctrl_shift_tab);
            return;
        }
        if f5 {
            self.open_file_op_dialog(FileOpKind::Copy);
            return;
        }
        if f6 {
            self.open_file_op_dialog(FileOpKind::Move);
            return;
        }
        if ctrl_1 || ctrl_2 || ctrl_3 {
            let column = if ctrl_1 {
                Some(BrowseColumn::Name)
            } else if ctrl_2 {
                Some(BrowseColumn::Modified)
            } else {
                Some(BrowseColumn::Size)
            };
            if let Some(column) = column {
                let id = self.active_pane;
                let can_sort = match id {
                    PaneId::Source => self.browse_mode,
                    PaneId::Destination => self.destination_open,
                };
                if can_sort {
                    let pane = self.pane_mut(id);
                    pane.sort.header_clicked(column);
                    pane.sort_entries();
                }
            }
        }
    }

    fn handle_escape(&mut self, ctx: &Context) {
        if self.preferences_open || self.shortcuts_open {
            return;
        }
        if self.file_op_dialog.is_some()
            || self.conflict_dialog.is_some()
            || self.planning_file_op.is_some()
            || self.file_op_running.is_some()
        {
            return;
        }
        let escape = ctx.input(|input| input.modifiers.is_none() && input.key_pressed(Key::Escape));
        if !escape {
            return;
        }
        if self.active.is_some() {
            self.cancel_active();
            ctx.input_mut(|input| {
                input.consume_key(egui::Modifiers::NONE, Key::Escape);
            });
            return;
        }
        let focused = ctx.memory(|memory| memory.focused());
        if focused == Some(widgets::text_field_id("find"))
            || focused == Some(widgets::text_field_id("root"))
            || focused == Some(widgets::text_field_id("file_name"))
        {
            return;
        }
        if focused == Some(widgets::text_field_id("dest_path")) {
            self.focus_source_pane(ctx);
            ctx.input_mut(|input| {
                input.consume_key(egui::Modifiers::NONE, Key::Escape);
            });
            return;
        }
        if focused == Some(destination_list_id()) {
            self.request_input_focus(FocusField::DestinationPath, FocusPlacement::Keep);
            ctx.input_mut(|input| {
                input.consume_key(egui::Modifiers::NONE, Key::Escape);
            });
            return;
        }
        if focused == Some(browse_list_id()) || focused == Some(results_list_id()) {
            let owner = if focused == Some(results_list_id()) {
                FocusField::Find
            } else {
                FocusField::In
            };
            self.request_input_focus(owner, FocusPlacement::Keep);
            ctx.input_mut(|input| {
                input.consume_key(egui::Modifiers::NONE, Key::Escape);
            });
            return;
        }
        let owner = if self.browse_mode {
            FocusField::In
        } else {
            FocusField::Find
        };
        self.request_input_focus(owner, FocusPlacement::Keep);
        ctx.input_mut(|input| {
            input.consume_key(egui::Modifiers::NONE, Key::Escape);
        });
    }

    fn pane(&self, id: PaneId) -> &FilePane {
        match id {
            PaneId::Source => &self.source,
            PaneId::Destination => &self.destination,
        }
    }

    fn pane_mut(&mut self, id: PaneId) -> &mut FilePane {
        match id {
            PaneId::Source => &mut self.source,
            PaneId::Destination => &mut self.destination,
        }
    }

    fn any_modal_open(&self) -> bool {
        self.shortcuts_open
            || self.preferences_open
            || self.file_op_dialog.is_some()
            || self.conflict_dialog.is_some()
            || self.planning_file_op.is_some()
            || self.file_op_running.is_some()
    }

    /// Keep the active pane in step with focus, but only when focus actually
    /// moved to a known control. A click on a pane background sets the active
    /// pane without moving keyboard focus, and must not be undone next frame.
    fn sync_active_from_focus(&mut self, ctx: &Context) {
        let focused = ctx.memory(|memory| memory.focused());
        if focused == self.last_focus_id {
            return;
        }
        self.last_focus_id = focused;
        let Some(id) = focused else {
            return;
        };
        if id == destination_list_id() || id == widgets::text_field_id("dest_path") {
            self.active_pane = PaneId::Destination;
        } else if id == browse_list_id()
            || id == results_list_id()
            || id == widgets::text_field_id("find")
            || id == widgets::text_field_id("root")
            || id == widgets::text_field_id("file_name")
            || id == widgets::text_field_id("include")
            || id == widgets::text_field_id("exclude")
        {
            self.active_pane = PaneId::Source;
        }
    }

    /// Tab / Shift+Tab inside a file list swaps the active pane while keeping
    /// focus on a list. Text fields are deliberately excluded so ghost-suggestion
    /// Tab handling and normal focus traversal stay unchanged.
    fn handle_list_tab(&mut self, ctx: &Context) {
        if self.any_modal_open() || !self.destination_open {
            return;
        }
        let focused = ctx.memory(|memory| memory.focused());
        let source_list = focused == Some(browse_list_id()) || focused == Some(results_list_id());
        let destination_list = focused == Some(destination_list_id());
        if !source_list && !destination_list {
            return;
        }
        let (tab, shift_tab) = ctx.input(|input| {
            let plain = input.modifiers.is_none();
            let shift = input.modifiers.shift
                && !input.modifiers.ctrl
                && !input.modifiers.alt
                && !input.modifiers.command;
            (
                plain && input.key_pressed(Key::Tab),
                shift && input.key_pressed(Key::Tab),
            )
        });
        if !tab && !shift_tab {
            return;
        }
        ctx.input_mut(|input| {
            input.consume_key(
                if shift_tab {
                    egui::Modifiers::SHIFT
                } else {
                    egui::Modifiers::NONE
                },
                Key::Tab,
            );
        });
        if destination_list {
            self.active_pane = PaneId::Source;
            self.focus_source_pane(ctx);
        } else {
            self.active_pane = PaneId::Destination;
            self.destination.focus_pending = true;
            self.focus_restore_pending = None;
            self.deferred_list_focus = Some(destination_list_id());
        }
    }

    fn tick_destination_animation(&mut self, ctx: &Context) {
        let target = if self.destination_open { 1.0 } else { 0.0 };
        if (self.destination_anim - target).abs() <= f32::EPSILON {
            self.destination_anim = target;
            return;
        }
        let dt = ctx.input(|input| input.stable_dt).clamp(0.0, 0.1);
        // Headless/test frames without a time source still advance the fold.
        let dt = if dt > 0.0 { dt } else { 1.0 / 60.0 };
        let duration = if self.destination_open {
            DESTINATION_OPEN_SECONDS
        } else {
            DESTINATION_CLOSE_SECONDS
        };
        let step = if duration > 0.0 { dt / duration } else { 1.0 };
        if self.destination_anim < target {
            self.destination_anim = (self.destination_anim + step).min(target);
        } else {
            self.destination_anim = (self.destination_anim - step).max(target);
        }
        ctx.request_repaint();
    }

    /// First open in a session starts in the Source's current folder. Folder,
    /// sort, and selection are preserved on later opens because initialization
    /// only runs while the Destination has no root.
    fn initialize_destination_if_needed(&mut self, ctx: &Context) {
        if self.destination.root.is_some() {
            return;
        }
        let source_root = if self.browse_mode {
            self.source
                .root
                .clone()
                .or_else(|| canonical_root(strip_quotes(self.root.trim())).ok())
        } else {
            self.result_root
                .clone()
                .or_else(|| self.source.root.clone())
                .or_else(|| canonical_root(strip_quotes(self.root.trim())).ok())
        };
        let Some(root) = source_root else {
            self.destination.path_error = Some("Source folder is not available.".to_string());
            return;
        };
        let seed = if self.source.root.as_deref() == Some(root.as_path()) {
            Some((
                self.source.entries.clone(),
                self.source.loaded,
                self.source.read_errors,
            ))
        } else {
            None
        };
        self.destination.cancel_pending();
        self.destination.pending_filter = None;
        self.destination.root = Some(root.clone());
        self.destination.history = vec![root.clone()];
        self.destination.history_index = 0;
        self.destination.path_input = root.display().to_string();
        self.destination.path_error = None;
        self.destination.error = None;
        self.destination.load_error = None;
        self.destination.sort = BrowseSort::default();
        self.destination.selection = None;
        self.destination.scroll_to_top = true;
        self.destination.focus_pending = true;
        match seed {
            Some((entries, loaded, read_errors)) => {
                self.destination.entries = entries;
                self.destination.loaded = loaded;
                self.destination.read_errors = read_errors;
                self.destination.sort_entries();
            }
            None => {
                self.destination.entries.clear();
                self.destination.loaded = false;
                self.destination.read_errors = 0;
            }
        }
        let filters = self.destination_filter_key();
        self.destination.request_refresh(filters, ctx);
    }

    fn open_destination_pane(&mut self, ctx: &Context) {
        self.initialize_destination_if_needed(ctx);
        self.destination_open = true;
        self.active_pane = PaneId::Destination;
        self.focus_destination_list(ctx);
        ctx.request_repaint();
    }

    fn open_or_focus_destination(&mut self, ctx: &Context) {
        if !self.destination_open {
            self.open_destination_pane(ctx);
            return;
        }
        if self.focused_in_destination(ctx) {
            return;
        }
        self.active_pane = PaneId::Destination;
        self.focus_destination_list(ctx);
    }

    fn focus_destination_list(&mut self, _ctx: &Context) {
        if !self.destination_open {
            return;
        }
        self.active_pane = PaneId::Destination;
        self.destination.focus_pending = true;
        self.focus_restore_pending = None;
        self.deferred_list_focus = Some(destination_list_id());
    }

    fn focused_in_destination(&self, ctx: &Context) -> bool {
        let focused = ctx.memory(|memory| memory.focused());
        focused == Some(destination_list_id())
            || focused == Some(widgets::text_field_id("dest_path"))
    }

    fn close_destination(&mut self, ctx: &Context) {
        if !self.destination_open {
            return;
        }
        self.destination_open = false;
        self.active_pane = PaneId::Source;
        self.focus_source_pane(ctx);
        ctx.request_repaint();
    }

    /// Return keyboard focus to the Source's visible list, or its path/query
    /// field when there is no list to hold it.
    fn focus_source_pane(&mut self, _ctx: &Context) {
        self.active_pane = PaneId::Source;
        self.focus_restore_pending = None;
        if self.browse_mode {
            if !self.source.entries.is_empty() {
                self.source.focus_pending = true;
                self.deferred_list_focus = Some(browse_list_id());
            } else {
                self.request_input_focus(FocusField::In, FocusPlacement::Keep);
            }
        } else if !self.rows.is_empty() {
            self.deferred_list_focus = Some(results_list_id());
        } else {
            self.request_input_focus(FocusField::Find, FocusPlacement::Keep);
        }
    }

    fn focus_destination_path(&mut self, ctx: &Context) {
        if !self.destination_open {
            self.open_destination_pane(ctx);
        }
        self.active_pane = PaneId::Destination;
        self.request_input_focus(FocusField::DestinationPath, FocusPlacement::SelectAll);
    }

    fn refresh_active_pane(&mut self) {
        match self.active_pane {
            PaneId::Source => {
                if self.browse_mode {
                    self.refresh_pane_now(PaneId::Source);
                }
            }
            PaneId::Destination => {
                if self.destination_open {
                    self.refresh_pane_now(PaneId::Destination);
                }
            }
        }
    }

    fn refresh_pane_now(&mut self, id: PaneId) {
        match id {
            PaneId::Source => {
                if self.source.root.is_none() {
                    self.activate_browse_scope();
                } else {
                    self.request_pane_refresh(PaneId::Source);
                }
            }
            PaneId::Destination => {
                if self.destination.root.is_none() {
                    let ctx = self.ctx.clone();
                    self.initialize_destination_if_needed(&ctx);
                } else {
                    self.request_pane_refresh(PaneId::Destination);
                }
            }
        }
    }

    fn request_pane_refresh(&mut self, id: PaneId) {
        let ctx = self.ctx.clone();
        match id {
            PaneId::Source => {
                let filters = self.browse_filter_key();
                self.source.request_refresh(filters, &ctx);
            }
            PaneId::Destination => {
                let filters = self.destination_filter_key();
                self.destination.request_refresh(filters, &ctx);
            }
        }
    }

    /// Destination listing filters use the global search filters except File
    /// name, which affects only the Source table.
    fn destination_filter_key(&self) -> BrowseFilterKey {
        let mut key = self.browse_filter_key();
        key.file_name.clear();
        key
    }

    fn destination_filter_count(&self) -> usize {
        count_active_filters(
            "",
            self.fuzzy_file_names,
            &self.include_globs,
            &self.exclude_globs,
            self.search_hidden,
            self.respect_gitignore,
            self.exclude_binary,
        )
    }

    fn route_pane_to(
        &mut self,
        id: PaneId,
        path: PathBuf,
        action: BrowseHistoryAction,
        force_refresh: bool,
    ) {
        let changed = self.pane_mut(id).route_to(path.clone(), action);
        match id {
            PaneId::Source => {
                if changed {
                    self.file_name.clear();
                }
                self.root = path.display().to_string();
                if changed || force_refresh {
                    self.request_pane_refresh(PaneId::Source);
                }
            }
            PaneId::Destination => {
                self.destination.path_input = path.display().to_string();
                self.destination.path_error = None;
                if changed || force_refresh {
                    self.request_pane_refresh(PaneId::Destination);
                }
            }
        }
    }

    fn pane_go_up(&mut self, id: PaneId) {
        let Some(parent) = self.pane(id).parent() else {
            return;
        };
        self.route_pane_to(id, parent, BrowseHistoryAction::Push, true);
    }

    fn pane_go_back(&mut self, id: PaneId) {
        let Some(path) = self.pane_mut(id).history_back() else {
            return;
        };
        self.route_pane_to(id, path, BrowseHistoryAction::Keep, true);
    }

    fn pane_go_forward(&mut self, id: PaneId) {
        let Some(path) = self.pane_mut(id).history_forward() else {
            return;
        };
        self.route_pane_to(id, path, BrowseHistoryAction::Keep, true);
    }

    fn commit_destination_path(&mut self) {
        let raw = strip_quotes(self.destination.path_input.trim()).to_owned();
        match canonical_root(&raw) {
            Ok(root) => {
                let action = if self.destination.root.is_none() {
                    BrowseHistoryAction::Reset
                } else if self.destination.root.as_deref() == Some(root.as_path()) {
                    BrowseHistoryAction::Keep
                } else {
                    BrowseHistoryAction::Push
                };
                self.route_pane_to(PaneId::Destination, root, action, true);
            }
            Err(message) => {
                self.destination.path_error = Some(
                    message
                        .replace("Search folder", "Destination folder")
                        .replace("Search path", "Destination path"),
                );
            }
        }
    }

    fn source_selection_paths(&self) -> Vec<PathBuf> {
        if self.browse_mode {
            self.source.selection.iter().cloned().collect()
        } else {
            let file_index = match self.selection {
                Some(Selection::Header(file)) => Some(file),
                Some(Selection::Line { file, .. }) => Some(file),
                None => None,
            };
            file_index
                .and_then(|index| self.files.get(index))
                .map(|file| vec![file.path.clone()])
                .unwrap_or_default()
        }
    }

    fn set_notice_hint(&mut self, message: String) {
        self.error = None;
        self.notice = Some(message);
    }

    fn open_file_op_dialog(&mut self, kind: FileOpKind) {
        if self.file_op_dialog.is_some()
            || self.conflict_dialog.is_some()
            || self.planning_file_op.is_some()
            || self.file_op_running.is_some()
        {
            return;
        }
        self.file_op_errors.clear();
        if !self.destination_open {
            self.set_notice_hint(format!(
                "Open the Destination pane (Ctrl+Right) before using {}.",
                kind.verb()
            ));
            return;
        }
        let Some(destination) = self.destination.root.clone() else {
            self.set_notice_hint(
                "The Destination pane has no folder to receive items.".to_string(),
            );
            return;
        };
        let sources = self.source_selection_paths();
        if sources.is_empty() {
            self.set_notice_hint(format!(
                "Select a Source item to {}.",
                kind.verb().to_lowercase()
            ));
            return;
        }
        self.error = None;
        self.notice = None;
        self.file_op_return_focus = self.ctx.memory(|memory| memory.focused());
        self.file_op_dialog = Some(FileOpDialogState {
            kind,
            sources,
            destination,
            focus_default: true,
        });
    }

    fn restore_file_op_focus(&mut self, ctx: &Context) {
        let id = self.file_op_return_focus.take();
        self.restore_focus_id(ctx, id);
    }

    /// Recompute the cached row index after a fold/rebuild. Keyboard movement
    /// itself updates `selection_row` directly and never scans the row list.
    fn sync_result_selection_row(&mut self) {
        self.selection_row = self.selection.and_then(|selection| {
            self.rows
                .iter()
                .position(|row| row.selection() == Some(selection))
        });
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
        let Some(limit) = crate::perf::env_u64("RIPSAW_PERF_CANCEL_MS") else {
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
            exclude_binary: self.exclude_binary,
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
        self.result_line_cache.clear();
        self.suggestions.result_extensions.clear();
        self.result_root = Some(result_root);
        self.selection = None;
        self.selection_row = None;
        self.max_line_number_digits = 2;
        self.last_summary = None;
        self.last_query = None;
        self.scroll_to_top = true;
        self.error = None;
        self.notice = None;

        let cache = self.cache.clone();
        let control = Arc::new(SearchControl::new());
        let worker_control = control.clone();
        let wake = Wakeup::new(&self.ctx);
        let worker_wake = wake.clone();
        let (sender, receiver) = mpsc::channel();
        let spawn_result = std::thread::Builder::new()
            .name("RipSaw-search".to_string())
            .spawn(move || {
                #[cfg(feature = "perf-instrument")]
                crate::perf::log("worker_start", "");
                #[cfg(feature = "perf-instrument")]
                let mut perf_first_sent = false;
                let summary = plan.run(Some(&cache), &worker_control, 0, |result| {
                    let sent = sender.send(SearchMessage::File(result)).is_ok();
                    if sent {
                        worker_wake.notify();
                    }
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
                if sender.send(SearchMessage::Done(summary)).is_ok() {
                    worker_wake.notify();
                }
            });
        match spawn_result {
            Ok(_) => {
                self.active = Some(ActiveSearch {
                    receiver,
                    control,
                    query,
                    started: Instant::now(),
                    wake,
                });
                self.browse_mode = false;
                self.source.pending_filter = None;
                self.source.cancel_pending();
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
        let mut backlog = false;
        if let Some(active) = self.active.as_ref() {
            loop {
                if messages.len() >= MAX_MESSAGES_PER_FRAME {
                    // More messages may still be queued. Drain them on the next
                    // frame immediately instead of waiting for the animation
                    // tick, so ingestion keeps up with a dense result stream.
                    backlog = true;
                    break;
                }
                match active.receiver.try_recv() {
                    Ok(message) => messages.push(message),
                    Err(TryRecvError::Empty) => {
                        // Clear the wake flag only after observing an empty
                        // queue, then re-check. A worker that sends between the
                        // drain and the clear is either seen by this re-check
                        // or sets the flag again and wakes us itself.
                        active.wake.clear();
                        match active.receiver.try_recv() {
                            Ok(message) => messages.push(message),
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => {
                                disconnected = true;
                                break;
                            }
                        }
                    }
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
        if backlog && self.active.is_some() {
            self.ctx.request_repaint();
        }
    }

    fn current_case_mode(&self) -> CaseMode {
        if self.case_sensitive {
            CaseMode::Sensitive
        } else if self.smart_case {
            CaseMode::Smart
        } else {
            CaseMode::Insensitive
        }
    }

    fn browse_filter_key(&self) -> BrowseFilterKey {
        BrowseFilterKey {
            file_name: self.file_name.clone(),
            fuzzy_file_names: self.fuzzy_file_names,
            include_globs: self.include_globs.clone(),
            exclude_globs: self.exclude_globs.clone(),
            search_hidden: self.search_hidden,
            respect_gitignore: self.respect_gitignore,
            exclude_binary: self.exclude_binary,
            case_mode: self.current_case_mode(),
        }
    }

    /// Load Browse for the first time. The startup root was already
    /// canonicalized by settings, but keep the same validation path as a
    /// manual commit.
    fn initialize_browse(&mut self) {
        let raw = strip_quotes(self.root.trim()).to_owned();
        match canonical_root(&raw) {
            Ok(root) => {
                self.root = root.display().to_string();
                self.source.root = Some(root.clone());
                self.source.history = vec![root];
                self.source.history_index = 0;
                self.source.entries.clear();
                self.source.loaded = false;
                self.source.read_errors = 0;
                self.source.error = None;
                self.source.load_error = None;
                self.request_pane_refresh(PaneId::Source);
            }
            Err(message) => self.source.error = Some(message),
        }
    }

    /// Make the current In value the browse scope, refreshing even when the
    /// path is unchanged (used when returning from a search).
    fn activate_browse_scope(&mut self) {
        let raw = strip_quotes(self.root.trim()).to_owned();
        match canonical_root(&raw) {
            Ok(root) => {
                let action = if self.source.root.is_none() {
                    BrowseHistoryAction::Reset
                } else if self.source.root.as_deref() == Some(root.as_path()) {
                    BrowseHistoryAction::Keep
                } else {
                    BrowseHistoryAction::Push
                };
                self.route_pane_to(PaneId::Source, root, action, true);
            }
            Err(message) => self.source.error = Some(message),
        }
    }

    fn enter_browse_mode(&mut self) {
        if self.browse_mode {
            return;
        }
        if let Some(active) = self.active.take() {
            active.control.cancel();
        }
        self.files.clear();
        self.folded.clear();
        self.rows.clear();
        self.result_line_cache.clear();
        self.selection = None;
        self.selection_row = None;
        self.result_root = None;
        self.max_line_number_digits = 2;
        self.last_summary = None;
        self.last_query = None;
        self.error = None;
        self.notice = None;
        self.scroll_to_top = false;
        self.suggestions.result_extensions.clear();
        self.browse_mode = true;
        self.source.pending_filter = None;
        self.activate_browse_scope();
    }

    fn commit_browse_root(&mut self) {
        let raw = strip_quotes(self.root.trim()).to_owned();
        match canonical_root(&raw) {
            Ok(root) => {
                let action = if self.source.root.is_none() {
                    BrowseHistoryAction::Reset
                } else if self.source.root.as_deref() == Some(root.as_path()) {
                    BrowseHistoryAction::Keep
                } else {
                    BrowseHistoryAction::Push
                };
                self.route_pane_to(PaneId::Source, root, action, true);
            }
            Err(message) => self.source.error = Some(message),
        }
    }

    #[cfg(test)]
    fn browse_go_back(&mut self) {
        self.pane_go_back(PaneId::Source);
    }

    fn refresh_browse_now(&mut self) {
        self.refresh_pane_now(PaneId::Source);
    }

    fn sync_browse_filters(&mut self, ctx: &Context, now: Instant) {
        if self.browse_mode && self.source.root.is_some() {
            let current = self.browse_filter_key();
            self.source.sync_filters(ctx, now, current);
        }
        if self.destination.root.is_some() {
            let current = self.destination_filter_key();
            self.destination.sync_filters(ctx, now, current);
        }
    }

    fn clear_browse_filters(&mut self) {
        let changed = !self.file_name.is_empty()
            || self.fuzzy_file_names
            || !self.include_globs.is_empty()
            || !self.exclude_globs.is_empty()
            || self.search_hidden
            || !self.respect_gitignore
            || !self.exclude_binary;
        self.file_name.clear();
        self.fuzzy_file_names = false;
        self.include_globs.clear();
        self.exclude_globs.clear();
        self.search_hidden = false;
        self.respect_gitignore = true;
        self.exclude_binary = true;
        if changed {
            if self.browse_mode && self.source.root.is_some() {
                self.request_pane_refresh(PaneId::Source);
            }
            if self.destination.root.is_some() {
                self.request_pane_refresh(PaneId::Destination);
            }
        }
    }

    fn poll_browse(&mut self) {
        self.source.poll();
        self.destination.poll();
    }

    #[cfg(test)]
    fn sort_browse_entries(&mut self) {
        self.source.sort_entries();
    }

    fn activate_browse_path(&mut self, path: &Path, is_dir: bool, binary: bool) {
        self.activate_pane_path(PaneId::Source, path, is_dir, binary);
    }

    fn activate_pane_path(&mut self, id: PaneId, path: &Path, is_dir: bool, binary: bool) {
        if is_dir {
            self.route_pane_to(id, path.to_path_buf(), BrowseHistoryAction::Push, true);
        } else if binary {
            self.open_default_path(path);
        } else {
            self.open_path(path, 1, 1);
        }
    }

    fn open_browse_selection(&mut self) {
        let Some(selected) = self.source.selection.clone() else {
            return;
        };
        let Some(entry) = self
            .source
            .entries
            .iter()
            .find(|entry| entry.path == selected)
            .cloned()
        else {
            self.source.selection = None;
            return;
        };
        self.activate_browse_path(&entry.path, entry.is_dir, entry.binary);
    }

    fn handle_browse_shortcuts(&mut self, ctx: &Context) {
        let id = self.active_pane;
        let active_browse = match id {
            PaneId::Source => self.browse_mode,
            PaneId::Destination => self.destination_open,
        };
        if !active_browse {
            return;
        }
        let (up, back, forward) = ctx.input(|input| {
            (
                input.modifiers.alt && input.key_pressed(Key::ArrowUp),
                input.modifiers.alt && input.key_pressed(Key::ArrowLeft),
                input.modifiers.alt && input.key_pressed(Key::ArrowRight),
            )
        });
        if up {
            self.pane_go_up(id);
        }
        if back {
            self.pane_go_back(id);
        }
        if forward {
            self.pane_go_forward(id);
        }
    }

    /// Ctrl+C with a file list focused puts the full path (folders included) of
    /// the selected row on the clipboard. egui delivers Ctrl+C as
    /// `Event::Copy` rather than a `Key::C` press, so it must be matched as an
    /// event. Text fields keep their own copy behavior: the shortcut only acts
    /// while a list has focus, and the event is consumed so nothing else also
    /// copies from the same key press.
    fn handle_copy_shortcut(&mut self, ctx: &Context) {
        let copy_pressed = ctx.input(|input| {
            input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::Copy))
        });
        if !copy_pressed {
            return;
        }
        let focused = ctx.memory(|memory| memory.focused());
        let path = if self.browse_mode && focused == Some(browse_list_id()) {
            self.source.selection.clone()
        } else if self.destination_open && focused == Some(destination_list_id()) {
            self.destination.selection.clone()
        } else if !self.browse_mode && focused == Some(results_list_id()) {
            self.selection
                .and_then(|selection| self.selection_target(selection))
                .map(|target| target.path)
        } else {
            None
        };
        let Some(path) = path else {
            return;
        };
        ctx.copy_text(fileops::display_path(&path));
        ctx.input_mut(|input| {
            input
                .events
                .retain(|event| !matches!(event, egui::Event::Copy));
        });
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
        self.sync_result_selection_row();
    }

    /// Apply keyboard commands for the focused search-results list. Returns an
    /// open request and an optional row that should be scrolled into view.
    fn handle_result_list_keys(
        &mut self,
        ui: &Ui,
        page_rows: usize,
        list_gained_focus: bool,
    ) -> (Option<Selection>, Option<usize>) {
        let mut open_request = None;
        let mut scroll_to_row = None;

        let valid_row = self.selection_row.filter(|index| {
            self.selection.is_some()
                && self.rows.get(*index).and_then(|row| row.selection()) == self.selection
        });
        let mut current = valid_row.or_else(|| {
            self.selection.and_then(|selection| {
                self.rows
                    .iter()
                    .position(|row| row.selection() == Some(selection))
            })
        });
        if current.is_none() {
            current = first_selectable_row(&self.rows);
        }
        self.selection_row = current;
        self.selection =
            current.and_then(|index| self.rows.get(index).and_then(|row| row.selection()));
        if list_gained_focus {
            scroll_to_row = current;
        }
        let Some(start_index) = current else {
            return (open_request, scroll_to_row);
        };
        let mut index = start_index;

        let keys = list_key_input(ui);
        let page = page_rows.max(1);

        if keys.up {
            if let Some(previous) = previous_selectable_row(&self.rows, index) {
                index = previous;
            } else {
                self.request_input_focus(FocusField::Find, FocusPlacement::Keep);
                return (open_request, scroll_to_row);
            }
        } else if keys.down {
            if let Some(next) = next_selectable_row(&self.rows, index) {
                index = next;
            }
        } else if keys.page_up {
            index = step_selectable_row(&self.rows, index, page, false);
        } else if keys.page_down {
            index = step_selectable_row(&self.rows, index, page, true);
        } else if keys.home {
            if let Some(first) = first_selectable_row(&self.rows) {
                index = first;
            }
        } else if keys.end {
            if let Some(last) = last_selectable_row(&self.rows) {
                index = last;
            }
        } else if keys.left {
            match self.rows.get(index).copied() {
                Some(RowRef::Line { file, .. }) => {
                    if let Some(header) = self
                        .rows
                        .iter()
                        .position(|row| *row == RowRef::Header(file))
                    {
                        index = header;
                    }
                }
                Some(RowRef::Header(file)) => {
                    let folded = self.folded.get(file).copied().unwrap_or(false);
                    if !folded {
                        self.toggle_file_fold(file);
                        return (open_request, self.selection_row);
                    }
                }
                _ => {}
            }
        } else if keys.right {
            if let Some(RowRef::Header(file)) = self.rows.get(index).copied() {
                let folded = self.folded.get(file).copied().unwrap_or(false);
                if folded {
                    self.toggle_file_fold(file);
                    return (open_request, self.selection_row);
                }
                if let Some(next) = next_selectable_row(&self.rows, index) {
                    if matches!(
                        self.rows.get(next),
                        Some(RowRef::Line { file: line_file, .. }) if *line_file == file
                    ) {
                        index = next;
                    }
                }
            }
        } else if keys.space {
            if let Some(RowRef::Header(file)) = self.rows.get(index).copied() {
                self.toggle_file_fold(file);
                return (open_request, self.selection_row);
            }
        } else if keys.enter {
            open_request = self.selection;
        } else if !keys.text.is_empty() {
            self.pattern.push_str(&keys.text);
            self.request_input_focus(FocusField::Find, FocusPlacement::CaretEnd);
            return (open_request, scroll_to_row);
        }

        if index != start_index {
            self.selection_row = Some(index);
            self.selection = self.rows.get(index).and_then(|row| row.selection());
            scroll_to_row = Some(index);
        }
        (open_request, scroll_to_row)
    }

    fn open_selection(&mut self, selection: Selection) {
        let Some(target) = self.selection_target(selection) else {
            self.set_error("The selected result is no longer available.");
            return;
        };
        self.open_path(&target.path, target.line, target.column);
    }

    fn open_path(&mut self, path: &Path, line: u64, column: u64) {
        let outcome = if let Some(editor) = &self.editor {
            editor.open(path, line, column)
        } else {
            open_with_default(path).map(|message| {
                format!(
                    "{message}. Configure [Editor] Command in RipSaw.ini to open at the exact line."
                )
            })
        };
        self.apply_open_outcome(outcome);
    }

    /// Open a non-text Browse file through its default Windows association:
    /// executables run, and documents, images, archives, and other linked types
    /// use whatever action Windows defines for them.
    fn open_default_path(&mut self, path: &Path) {
        self.apply_open_outcome(open_with_default(path));
    }

    fn apply_open_outcome(&mut self, outcome: Result<String, String>) {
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
                        let shortcuts = widgets::menu_bar_item(ui, "Shortcuts", &palette)
                            .on_hover_text("Open the keyboard shortcut reference (F1)");
                        if widgets::activated(ui, &shortcuts) {
                            self.focus_restore_pending = None;
                            self.shortcuts_return_focus = ctx.memory(|memory| memory.focused());
                            self.shortcuts_open = true;
                        }
                        let response = widgets::menu_bar_item(ui, "Preferences", &palette)
                            .on_hover_text("Open preferences (Ctrl+,)");
                        if widgets::activated(ui, &response) {
                            self.open_preferences(ctx);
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
            focus_initial: self.preferences_focus_pending,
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
        if actions.open_shortcuts {
            self.focus_restore_pending = None;
            self.shortcuts_return_focus = ctx.memory(|memory| memory.focused());
            self.shortcuts_open = true;
        }
        self.preferences_open = open;
        if self.preferences_open {
            self.preferences_focus_pending = false;
        }
    }

    fn render_shortcuts_window(&mut self, ctx: &Context) {
        if !self.shortcuts_open {
            return;
        }
        let palette = self.palette;
        let response = egui::Modal::new(Id::new("shortcuts_modal"))
            .frame(
                egui::Frame::new()
                    .fill(palette.panel_bg)
                    .stroke(Stroke::new(HAIRLINE_WIDTH, palette.border))
                    .corner_radius(CornerRadius::same(RADIUS_CONTAINER))
                    .inner_margin(Margin::same(SPACE_3 as i8))
                    .shadow(egui::epaint::Shadow::NONE),
            )
            .show(ctx, |ui| {
                ui.set_width(680.0);
                ui.label(
                    RichText::new("Keyboard shortcuts")
                        .font(widgets::ui_font(FONT_TITLE))
                        .color(palette.text_strong),
                );
                ui.add_space(SPACE_2);
                let scroll_height = (ctx.screen_rect().height() - 140.0).max(120.0);
                egui::ScrollArea::vertical()
                    .id_salt("shortcuts_scroll")
                    .max_height(scroll_height)
                    .show(ui, |ui| {
                        ui.columns(2, |columns| {
                            shortcut_section(
                                &mut columns[0],
                                "Panes",
                                &[
                                    ("Ctrl+F / Ctrl+L", "Focus Find / In"),
                                    ("Ctrl+Shift+L", "Focus Destination path"),
                                    ("Ctrl+Shift+F", "Open or focus Filters"),
                                    ("Ctrl+Right / Ctrl+Left", "Open / close Destination pane"),
                                    ("Ctrl+Tab / Ctrl+Shift+Tab", "Next / previous focus stop"),
                                    ("Ctrl+, / F1", "Preferences / shortcuts"),
                                    ("Esc", "Back or cancel"),
                                ],
                                &palette,
                            );
                            shortcut_section(
                                &mut columns[0],
                                "Browse",
                                &[
                                    ("Enter / Right", "Open file / enter folder"),
                                    ("Left / Alt+Up", "Parent folder"),
                                    ("Alt+Left / Alt+Right", "Back / forward"),
                                    ("Ctrl+R", "Refresh the active folder"),
                                    ("Tab / Shift+Tab", "Switch Source / Destination list"),
                                    ("Ctrl+1 / 2 / 3", "Sort Name / Modified / Size"),
                                ],
                                &palette,
                            );
                            shortcut_section(
                                &mut columns[1],
                                "Lists",
                                &[
                                    ("Up / Down", "Move selection; Up at first returns"),
                                    ("PageUp / PageDown", "Move one page"),
                                    ("Home / End", "First / last row"),
                                    ("Enter / Space", "Open / fold result header"),
                                    ("Left / Right", "Parent or collapse / expand"),
                                    ("Ctrl+C", "Copy the selected path"),
                                    ("Type text", "Filter Source / select in Destination"),
                                ],
                                &palette,
                            );
                            shortcut_section(
                                &mut columns[1],
                                "Files",
                                &[
                                    ("F5", "Copy Source selection to Destination"),
                                    ("F6", "Move Source selection to Destination"),
                                ],
                                &palette,
                            );
                            shortcut_section(
                                &mut columns[1],
                                "Text fields",
                                &[
                                    ("Enter", "Run search or commit folder"),
                                    ("Down", "Enter the visible list"),
                                    ("Tab / Shift+Tab", "Accept suggestion / move focus"),
                                    ("Esc", "Dismiss suggestion"),
                                ],
                                &palette,
                            );
                        });
                    });
                ui.add_space(SPACE_1);
                ui.label(
                    RichText::new(
                        "File name is focused at startup · Esc or click outside to close",
                    )
                    .font(widgets::ui_font(FONT_SMALL))
                    .color(palette.muted),
                );
            });
        if response.should_close() {
            self.shortcuts_open = false;
            self.restore_shortcuts_return_focus(ctx);
        }
    }

    fn poll_file_op(&mut self) {
        if self.planning_file_op.is_some() {
            let received = self
                .planning_file_op
                .as_ref()
                .expect("planning operation checked above")
                .receiver
                .try_recv();
            match received {
                Ok(result) => {
                    if let Some(planning) = self.planning_file_op.take() {
                        self.finish_file_op_planning(planning, result);
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.planning_file_op = None;
                    self.error =
                        Some("The file operation planner stopped unexpectedly.".to_string());
                    self.notice = None;
                    let ctx = self.ctx.clone();
                    self.restore_file_op_focus(&ctx);
                }
            }
            return;
        }
        let mut done = None;
        if let Some(running) = self.file_op_running.as_mut() {
            loop {
                match running.receiver.try_recv() {
                    Ok(OperationEvent::Progress(progress)) => running.progress = progress,
                    Ok(OperationEvent::Done(summary)) => {
                        done = Some(summary);
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        done = Some(fileops::OperationSummary {
                            kind: running.kind,
                            cancelled: false,
                            copied: 0,
                            moved: 0,
                            skipped: 0,
                            failed: 1,
                            top_level_targets: Vec::new(),
                            errors: vec![fileops::OpError {
                                path: running.destination.clone(),
                                message: "The file operation worker stopped unexpectedly."
                                    .to_string(),
                            }],
                        });
                        break;
                    }
                }
            }
        }
        if let Some(summary) = done {
            if let Some(running) = self.file_op_running.take() {
                self.finish_file_op(running, summary);
            }
        }
    }

    fn finish_file_op(&mut self, running: RunningFileOp, summary: fileops::OperationSummary) {
        if self.destination.root.is_some() {
            if self.destination_open
                && self.destination.root.as_deref() == Some(running.destination.as_path())
            {
                if let Some(target) = summary.top_level_targets.first().cloned() {
                    self.destination.select_after_refresh = Some(target);
                }
            }
            self.request_pane_refresh(PaneId::Destination);
        }
        // Do not disturb a running search's results view. A Source browse
        // listing may have lost (or gained) items and is refreshed.
        if self.browse_mode && self.source.root.is_some() {
            self.request_pane_refresh(PaneId::Source);
        }
        let label = if summary.cancelled {
            format!("{} cancelled", summary.kind.verb())
        } else {
            format!("{} complete", summary.kind.verb())
        };
        self.notice = Some(format!(
            "{label} — copied {}, moved {}, skipped {}, failed {}",
            summary.copied, summary.moved, summary.skipped, summary.failed
        ));
        self.error = None;
        self.file_op_errors = summary
            .errors
            .iter()
            .map(|error| format!("{}: {}", fileops::display_path(&error.path), error.message))
            .collect();
        let ctx = self.ctx.clone();
        self.restore_file_op_focus(&ctx);
    }

    fn start_operation(&mut self, plan: OperationPlan, kind: FileOpKind) {
        let destination = plan.destination.clone();
        let total_items = plan.total_items;
        let total_bytes = plan.total_bytes;
        let cancel = Arc::new(AtomicBool::new(false));
        let wakeup = Wakeup::new(&self.ctx);
        let wake: fileops::Wake = Arc::new(move || wakeup.notify());
        match fileops::spawn_operation(plan, cancel.clone(), Some(wake)) {
            Ok(receiver) => {
                self.file_op_errors.clear();
                self.notice = None;
                self.error = None;
                self.file_op_running = Some(RunningFileOp {
                    receiver,
                    cancel,
                    kind,
                    destination,
                    progress: fileops::OperationProgress {
                        current: String::new(),
                        items_done: 0,
                        items_total: total_items,
                        bytes_done: 0,
                        bytes_total: total_bytes,
                    },
                    focus_cancel: true,
                });
            }
            Err(err) => {
                self.error = Some(err);
                self.notice = None;
                let ctx = self.ctx.clone();
                self.restore_file_op_focus(&ctx);
            }
        }
    }

    /// Start guard validation and conflict pre-scan on a worker so a slow or
    /// network destination cannot block the UI.
    fn confirm_file_op(&mut self, dialog: FileOpDialogState) {
        let kind = dialog.kind;
        let sources = dialog.sources;
        let destination = dialog.destination;
        let plan_sources = sources.clone();
        let plan_destination = destination.clone();
        let (sender, receiver) = mpsc::channel();
        let wakeup = Wakeup::new(&self.ctx);
        let wake = move || wakeup.notify();
        let spawned = std::thread::Builder::new()
            .name("RipSaw-fileop-plan".to_string())
            .spawn(move || {
                let result = fileops::validate_request(kind, &plan_sources, &plan_destination).map(
                    |validation| {
                        let conflicts =
                            fileops::scan_conflicts(&validation.actionable, &plan_destination);
                        (validation, conflicts)
                    },
                );
                let _ = sender.send(result);
                wake();
            });
        match spawned {
            Ok(_) => {
                self.planning_file_op = Some(PlanningFileOp {
                    receiver,
                    kind,
                    destination,
                    focus_cancel: true,
                });
            }
            Err(err) => {
                self.error = Some(format!("Could not start the file operation planner: {err}"));
                self.notice = None;
                let ctx = self.ctx.clone();
                self.restore_file_op_focus(&ctx);
            }
        }
    }

    fn finish_file_op_planning(
        &mut self,
        planning: PlanningFileOp,
        result: Result<(fileops::Validation, Vec<fileops::Conflict>), String>,
    ) {
        match result {
            Ok((validation, conflicts)) => {
                if validation.actionable.is_empty() {
                    self.error = None;
                    self.notice = Some(validation.noop_messages.join(" "));
                    let ctx = self.ctx.clone();
                    self.restore_file_op_focus(&ctx);
                    return;
                }
                if conflicts.is_empty() {
                    let plan = fileops::plan_operation(
                        planning.kind,
                        &validation.actionable,
                        &planning.destination,
                        &[],
                        &HashMap::new(),
                    );
                    self.start_operation(plan, planning.kind);
                } else {
                    self.conflict_dialog = Some(ConflictDialogState {
                        kind: planning.kind,
                        sources: validation.actionable,
                        destination: planning.destination,
                        conflicts,
                        index: 0,
                        decisions: HashMap::new(),
                        apply_all: false,
                        focus_default: true,
                    });
                }
            }
            Err(message) => {
                self.error = Some(message);
                self.notice = None;
                let ctx = self.ctx.clone();
                self.restore_file_op_focus(&ctx);
            }
        }
    }

    fn apply_conflict_choice(&mut self, mut dialog: ConflictDialogState, choice: ConflictChoice) {
        let Some(current) = dialog.conflicts.get(dialog.index).cloned() else {
            self.conflict_dialog = None;
            return;
        };
        dialog.decisions.insert(current.target, choice);
        if dialog.apply_all {
            for conflict in dialog.conflicts.iter().skip(dialog.index + 1) {
                dialog.decisions.insert(conflict.target.clone(), choice);
            }
            dialog.index = dialog.conflicts.len();
        } else {
            dialog.index += 1;
        }
        if dialog.index >= dialog.conflicts.len() {
            let plan = fileops::plan_operation(
                dialog.kind,
                &dialog.sources,
                &dialog.destination,
                &dialog.conflicts,
                &dialog.decisions,
            );
            self.start_operation(plan, dialog.kind);
        } else {
            dialog.focus_default = true;
            self.conflict_dialog = Some(dialog);
        }
    }

    fn render_file_op_dialogs(&mut self, ctx: &Context) {
        if self.planning_file_op.is_some() {
            self.render_file_op_planning(ctx);
        } else if self.file_op_running.is_some() {
            self.render_file_op_progress(ctx);
        } else if self.conflict_dialog.is_some() {
            self.render_conflict_dialog(ctx);
        } else if self.file_op_dialog.is_some() {
            self.render_confirm_dialog(ctx);
        }
    }

    fn render_file_op_planning(&mut self, ctx: &Context) {
        let Some(planning) = self.planning_file_op.as_ref() else {
            return;
        };
        let palette = self.palette;
        let kind = planning.kind;
        let focus_cancel = planning.focus_cancel;
        let mut cancel = false;
        let _modal = egui::Modal::new(Id::new("fileop_planning_modal"))
            .frame(file_op_modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(460.0);
                ui.label(
                    RichText::new(format!("Checking {} destination…", kind.verb()))
                        .font(widgets::ui_font(FONT_TITLE))
                        .color(palette.text_strong),
                );
                ui.add_space(SPACE_2);
                ui.horizontal(|ui| {
                    widgets::progress_indicator(ui, 18.0, palette.accent);
                    ui.label(
                        RichText::new("Checking for existing items…")
                            .font(widgets::ui_font(FONT_UI))
                            .color(palette.muted),
                    );
                });
                ui.add_space(SPACE_3);
                ui.horizontal(|ui| {
                    let response = widgets::sized_button(
                        ui,
                        "Cancel",
                        ButtonRole::Secondary,
                        true,
                        &palette,
                        Some("Cancel (Esc)"),
                    );
                    if focus_cancel {
                        response.request_focus();
                    }
                    let cancel_focused = response.has_focus();
                    let enter = ui.input(|input| input.key_pressed(Key::Enter));
                    if widgets::activated(ui, &response) || (enter && cancel_focused) {
                        cancel = true;
                    }
                });
            });
        if cancel {
            if let Some(planning) = self.planning_file_op.take() {
                self.notice = Some(format!("{} cancelled.", planning.kind.verb()));
                let ctx = self.ctx.clone();
                self.restore_file_op_focus(&ctx);
            }
        } else if let Some(planning) = self.planning_file_op.as_mut() {
            if focus_cancel {
                planning.focus_cancel = false;
            }
        }
    }

    fn render_confirm_dialog(&mut self, ctx: &Context) {
        let Some(mut dialog) = self.file_op_dialog.take() else {
            return;
        };
        let palette = self.palette;
        let kind = dialog.kind;
        let mut confirm = false;
        let mut cancel = false;
        let modal = egui::Modal::new(Id::new("fileop_confirm_modal"))
            .frame(file_op_modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(460.0);
                ui.label(
                    RichText::new(format!(
                        "{} {}",
                        kind.verb(),
                        if dialog.sources.len() == 1 {
                            "item"
                        } else {
                            "items"
                        }
                    ))
                    .font(widgets::ui_font(FONT_TITLE))
                    .color(palette.text_strong),
                );
                ui.add_space(SPACE_2);
                ui.label(
                    RichText::new("Source")
                        .font(widgets::ui_font(FONT_SMALL))
                        .color(palette.muted),
                );
                for source in &dialog.sources {
                    ui.add(
                        Label::new(
                            RichText::new(fileops::display_path(source))
                                .font(widgets::ui_font(FONT_UI))
                                .color(palette.text),
                        )
                        .wrap()
                        .selectable(false),
                    );
                }
                ui.add_space(SPACE_2);
                ui.label(
                    RichText::new("Destination folder")
                        .font(widgets::ui_font(FONT_SMALL))
                        .color(palette.muted),
                );
                ui.add(
                    Label::new(
                        RichText::new(fileops::display_path(&dialog.destination))
                            .font(widgets::ui_font(FONT_UI))
                            .color(palette.text),
                    )
                    .wrap()
                    .selectable(false),
                );
                ui.add_space(SPACE_3);
                ui.horizontal(|ui| {
                    let action = widgets::sized_button(
                        ui,
                        kind.verb(),
                        ButtonRole::Primary,
                        true,
                        &palette,
                        Some("Confirm (Enter)"),
                    );
                    let cancel_response = widgets::sized_button(
                        ui,
                        "Cancel",
                        ButtonRole::Secondary,
                        true,
                        &palette,
                        Some("Cancel (Esc)"),
                    );
                    if dialog.focus_default {
                        action.request_focus();
                        dialog.focus_default = false;
                    }
                    let action_focused = action.has_focus();
                    let cancel_focused = cancel_response.has_focus();
                    let enter = ui.input(|input| input.key_pressed(Key::Enter));
                    if widgets::activated(ui, &action)
                        || (enter && !action_focused && !cancel_focused)
                    {
                        confirm = true;
                    }
                    if widgets::activated(ui, &cancel_response) || (enter && cancel_focused) {
                        cancel = true;
                    }
                });
            });
        if modal.should_close() && !confirm {
            cancel = true;
        }
        if confirm {
            self.confirm_file_op(dialog);
        } else if cancel {
            self.notice = Some(format!("{} cancelled.", kind.verb()));
            self.file_op_dialog = None;
            self.restore_file_op_focus(ctx);
        } else {
            self.file_op_dialog = Some(dialog);
        }
    }

    fn render_conflict_dialog(&mut self, ctx: &Context) {
        let Some(mut dialog) = self.conflict_dialog.take() else {
            return;
        };
        let palette = self.palette;
        let kind = dialog.kind;
        let mut choice: Option<ConflictChoice> = None;
        let mut cancel = false;
        let modal = egui::Modal::new(Id::new("fileop_conflict_modal"))
            .frame(file_op_modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(520.0);
                let total = dialog.conflicts.len();
                ui.label(
                    RichText::new("Destination already contains this item")
                        .font(widgets::ui_font(FONT_TITLE))
                        .color(palette.text_strong),
                );
                ui.add_space(SPACE_2);
                if let Some(conflict) = dialog.conflicts.get(dialog.index) {
                    ui.label(
                        RichText::new(format!("Conflict {} of {}", dialog.index + 1, total))
                            .font(widgets::ui_font(FONT_SMALL))
                            .color(palette.muted),
                    );
                    ui.add_space(SPACE_1);
                    ui.label(
                        RichText::new("Source")
                            .font(widgets::ui_font(FONT_SMALL))
                            .color(palette.muted),
                    );
                    ui.add(
                        Label::new(
                            RichText::new(fileops::display_path(&conflict.source))
                                .font(widgets::ui_font(FONT_UI))
                                .color(palette.text),
                        )
                        .wrap()
                        .selectable(false),
                    );
                    ui.add_space(SPACE_1);
                    ui.label(
                        RichText::new("Existing destination item")
                            .font(widgets::ui_font(FONT_SMALL))
                            .color(palette.muted),
                    );
                    ui.add(
                        Label::new(
                            RichText::new(fileops::display_path(&conflict.target))
                                .font(widgets::ui_font(FONT_UI))
                                .color(palette.text),
                        )
                        .wrap()
                        .selectable(false),
                    );
                }
                ui.add_space(SPACE_2);
                let chip_rect = Rect::from_min_size(
                    Pos2::new(ui.cursor().left(), ui.cursor().top()),
                    Vec2::new(widgets::chip_width(ui, "Apply to all"), CHIP_HEIGHT),
                );
                let _ = ui.allocate_rect(chip_rect, Sense::hover());
                let toggle = widgets::toggle_chip(
                    ui,
                    chip_rect,
                    "Apply to all",
                    dialog.apply_all,
                    true,
                    &palette,
                    Some("Use this choice for every remaining conflict"),
                );
                if widgets::activated(ui, &toggle) {
                    dialog.apply_all = !dialog.apply_all;
                }
                let toggle_focused = toggle.has_focus();
                ui.add_space(SPACE_3);
                ui.horizontal(|ui| {
                    let replace = widgets::sized_button(
                        ui,
                        "Replace",
                        ButtonRole::Secondary,
                        true,
                        &palette,
                        Some("Overwrite the existing item"),
                    );
                    let skip = widgets::sized_button(
                        ui,
                        "Skip",
                        ButtonRole::Primary,
                        true,
                        &palette,
                        Some("Keep the existing item (safe default)"),
                    );
                    let cancel_response = widgets::sized_button(
                        ui,
                        "Cancel",
                        ButtonRole::Secondary,
                        true,
                        &palette,
                        Some("Stop the operation"),
                    );
                    if dialog.focus_default {
                        skip.request_focus();
                        dialog.focus_default = false;
                    }
                    let replace_focused = replace.has_focus();
                    let skip_focused = skip.has_focus();
                    let cancel_focused = cancel_response.has_focus();
                    let enter = ui.input(|input| input.key_pressed(Key::Enter));
                    let default_enter = enter
                        && !replace_focused
                        && !skip_focused
                        && !cancel_focused
                        && !toggle_focused;
                    if widgets::activated(ui, &replace) {
                        choice = Some(ConflictChoice::Replace);
                    } else if widgets::activated(ui, &skip) || default_enter {
                        choice = Some(ConflictChoice::Skip);
                    }
                    if widgets::activated(ui, &cancel_response) || (enter && cancel_focused) {
                        cancel = true;
                    }
                });
            });
        if modal.should_close() && choice.is_none() {
            cancel = true;
        }
        if cancel {
            self.notice = Some(format!("{} cancelled.", kind.verb()));
            self.conflict_dialog = None;
            self.restore_file_op_focus(ctx);
        } else if let Some(choice) = choice {
            self.apply_conflict_choice(dialog, choice);
        } else {
            self.conflict_dialog = Some(dialog);
        }
    }

    fn render_file_op_progress(&mut self, ctx: &Context) {
        let Some(running) = self.file_op_running.as_ref() else {
            return;
        };
        let palette = self.palette;
        let kind = running.kind;
        let progress = running.progress.clone();
        let focus_cancel = running.focus_cancel;
        let mut cancel_requested = false;
        let _modal = egui::Modal::new(Id::new("fileop_progress_modal"))
            .frame(file_op_modal_frame(&palette))
            .show(ctx, |ui| {
                ui.set_width(460.0);
                let title = format!("{}…", kind.verb());
                ui.label(
                    RichText::new(title)
                        .font(widgets::ui_font(FONT_TITLE))
                        .color(palette.text_strong),
                );
                ui.add_space(SPACE_2);
                if !progress.current.is_empty() {
                    ui.add(
                        Label::new(
                            RichText::new(&progress.current)
                                .font(widgets::ui_font(FONT_UI))
                                .color(palette.text),
                        )
                        .wrap()
                        .selectable(false),
                    );
                }
                ui.add_space(SPACE_2);
                let total = progress.items_total.max(1);
                let item_number = (progress.items_done + 1).min(total);
                ui.label(
                    RichText::new(format!(
                        "Item {} of {}",
                        format_count(item_number as u64),
                        format_count(progress.items_total as u64)
                    ))
                    .font(widgets::ui_font(FONT_UI))
                    .color(palette.muted),
                );
                let byte_text = match progress.bytes_total {
                    Some(bytes_total) => format!(
                        "{} of {}",
                        format_browse_size(progress.bytes_done),
                        format_browse_size(bytes_total)
                    ),
                    None => format!("{} copied", format_browse_size(progress.bytes_done)),
                };
                ui.label(
                    RichText::new(byte_text)
                        .font(widgets::ui_font(FONT_UI))
                        .color(palette.muted),
                );
                ui.add_space(SPACE_3);
                ui.horizontal(|ui| {
                    let response = widgets::sized_button(
                        ui,
                        "Cancel",
                        ButtonRole::Secondary,
                        true,
                        &palette,
                        Some("Cancel the operation (Esc)"),
                    );
                    if focus_cancel {
                        response.request_focus();
                    }
                    let cancel_focused = response.has_focus();
                    let enter = ui.input(|input| input.key_pressed(Key::Enter));
                    if widgets::activated(ui, &response) || (enter && cancel_focused) {
                        cancel_requested = true;
                    }
                });
            });
        if let Some(running) = self.file_op_running.as_mut() {
            if cancel_requested {
                running
                    .cancel
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            if focus_cancel {
                running.focus_cancel = false;
            }
        }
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
            self.exclude_binary,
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

        // File name row. This is the first field and receives focus at startup
        // so files can be narrowed by name or extension before anything else.
        let (_, row_rect) = ui.allocate_space(Vec2::new(content_width, CONTROL_HEIGHT));
        let row_center_y = row_rect.center().y;
        ui.painter().text(
            Pos2::new(row_rect.left(), row_center_y),
            Align2::LEFT_CENTER,
            "File name",
            widgets::ui_font(FONT_UI),
            palette.text,
        );
        let file_name_rect = Rect::from_min_size(
            Pos2::new(row_rect.left() + field_left_offset, row_rect.top()),
            Vec2::new((content_width - field_left_offset).max(120.0), field_height),
        );
        let file_name_response = {
            let root_field = &self.root;
            let result_root = self.result_root.as_deref();
            let history = &self.history;
            let extensions = &self.suggestions.result_extensions;
            let live_root_cache = &mut self.suggestions.live_root_cache;
            let top_level_cache = &mut self.suggestions.top_level_cache;
            let field_state = &mut self.suggestions.file_name_field;
            let file_name = &mut self.file_name;
            let mut candidate = |value: &str, gained: bool| {
                // An empty File name field has nothing to complete; Tab moves
                // on to Find instead of accepting a remembered suggestion.
                if value.trim().is_empty() {
                    return None;
                }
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
                widgets::text_field_id("file_name"),
                file_name,
                "*.rs; utils",
                &palette,
                field_state,
                &mut candidate,
            )
        };
        let file_name_chars = self.file_name.chars().count();
        self.apply_focus_request(
            ui,
            &file_name_response,
            FocusField::FileName,
            file_name_chars,
        );
        if file_name_response.has_focus() {
            self.focus_region = FocusRegion::FileName;
        }
        let enter = ui.input(|input| input.key_pressed(Key::Enter));
        if (file_name_response.has_focus() || file_name_response.lost_focus()) && enter {
            // egui's single-line edit finishes input on Enter. Enter is an app
            // command here, so keep the field's focus and the documented
            // Enter -> Down keyboard flow intact.
            file_name_response.request_focus();
            if self.pattern.is_empty() {
                actions.commit_root = true;
            } else {
                actions.start_search = true;
            }
        }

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
                widgets::text_field_id("find"),
                pattern,
                "Search text (literal, regex, or fuzzy)",
                &palette,
                field_state,
                &mut candidate,
            )
        };
        let find_chars = self.pattern.chars().count();
        self.apply_focus_request(ui, &find_response, FocusField::Find, find_chars);
        if find_response.has_focus() {
            self.focus_region = FocusRegion::Find;
        }
        let enter = ui.input(|input| input.key_pressed(Key::Enter));
        if (find_response.has_focus() || find_response.lost_focus()) && enter {
            find_response.request_focus();
            actions.start_search = true;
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
            Some("Start a search (Enter in File name, Find, or In)"),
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
        let open_enabled = if self.browse_mode {
            self.source.selection.is_some()
        } else {
            self.selection.is_some()
        };
        let open_response = widgets::action_button(
            ui,
            open_rect,
            "Open",
            ButtonRole::Secondary,
            open_enabled,
            &palette,
            Some(if self.browse_mode {
                "Open the selected folder or file (text in the editor, other files with their default action)"
            } else {
                "Open the selected hit in your editor"
            }),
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
                widgets::text_field_id("root"),
                root,
                "Search folder",
                &palette,
                field_state,
                &mut candidate,
            )
        };
        let root_chars = self.root.chars().count();
        self.apply_focus_request(ui, &location_response, FocusField::In, root_chars);
        if location_response.has_focus() {
            self.focus_region = FocusRegion::In;
        }
        let enter = ui.input(|input| input.key_pressed(Key::Enter));
        if (location_response.has_focus() || location_response.lost_focus()) && enter {
            location_response.request_focus();
            if self.pattern.is_empty() {
                actions.commit_root = true;
            } else {
                actions.start_search = true;
            }
        }
        if location_response.lost_focus() && !enter && (self.browse_mode || self.pattern.is_empty())
        {
            actions.commit_root = true;
        }
        let enter_list =
            ui.input(|input| input.key_pressed(Key::ArrowDown) && input.modifiers.is_none());
        if enter_list
            && !self.preferences_open
            && !self.shortcuts_open
            && self.has_visible_list()
            && (file_name_response.has_focus()
                || find_response.has_focus()
                || location_response.has_focus())
        {
            // Consume the handoff key, or the list would receive the same
            // Down and immediately advance past the row it just selected.
            ui.input_mut(|input| {
                input.consume_key(egui::Modifiers::NONE, Key::ArrowDown);
            });
            let ctx = ui.ctx().clone();
            self.focus_visible_list(&ctx);
        }

        let browse_rect = Rect::from_min_size(
            Pos2::new(row_rect.right() - BROWSE_WIDTH, row_rect.top()),
            Vec2::new(BROWSE_WIDTH, field_height),
        );
        let browse_tooltip = if self.browse_mode {
            "Choose a folder to browse"
        } else {
            "Choose a search folder"
        };
        let browse_response = widgets::action_button(
            ui,
            browse_rect,
            "Browse",
            ButtonRole::Secondary,
            true,
            &palette,
            Some(browse_tooltip),
        );
        if widgets::activated(ui, &browse_response) {
            let title = if self.browse_mode {
                "Choose a folder"
            } else {
                "Choose a search folder"
            };
            let mut dialog = rfd::FileDialog::new().set_title(title);
            let current = Path::new(strip_quotes(self.root.trim()));
            if current.is_dir() {
                dialog = dialog.set_directory(current);
            }
            if let Some(folder) = dialog.pick_folder() {
                self.root = folder.display().to_string();
                actions.root_picked = true;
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
            format!("Hide filters ({filter_count} active) · Ctrl+Shift+F")
        } else {
            format!("Show filters ({filter_count} active) · Ctrl+Shift+F")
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

        // Row 1: Include and Exclude.
        let row_rect = Rect::from_min_size(inner.min, Vec2::new(inner_width, CONTROL_HEIGHT));
        let row_center_y = row_rect.center().y;
        let label_font = widgets::ui_font(FONT_SMALL);
        ui.painter().text(
            Pos2::new(row_rect.left(), row_center_y),
            Align2::LEFT_CENTER,
            "Include",
            label_font.clone(),
            palette.muted,
        );
        let include_rect = Rect::from_min_size(
            Pos2::new(
                row_rect.left() + FILTER_LABEL_WIDTH + SPACE_2,
                row_rect.top(),
            ),
            Vec2::new(field_width, CONTROL_HEIGHT),
        );
        let include_response = {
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
                widgets::text_field_id("include"),
                include_globs,
                "*.rs; *.toml",
                palette,
                field_state,
                &mut candidate,
            )
        };

        let include_chars = self.include_globs.chars().count();
        self.apply_focus_request(ui, &include_response, FocusField::Include, include_chars);

        let exclude_label_left = row_rect.left() + right_column_left;
        ui.painter().text(
            Pos2::new(exclude_label_left, row_center_y),
            Align2::LEFT_CENTER,
            "Exclude",
            label_font.clone(),
            palette.muted,
        );
        let exclude_rect = Rect::from_min_size(
            Pos2::new(
                exclude_label_left + FILTER_LABEL_WIDTH + SPACE_2,
                row_rect.top(),
            ),
            Vec2::new(field_width, CONTROL_HEIGHT),
        );
        let exclude_response = {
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
                widgets::text_field_id("exclude"),
                exclude_globs,
                "target; node_modules",
                palette,
                field_state,
                &mut candidate,
            )
        };

        // Row 2: file-name and scope toggles, then the resolved editor.
        let row_rect = Rect::from_min_size(
            Pos2::new(inner.left(), row_rect.bottom() + SPACE_2),
            Vec2::new(inner_width, CHIP_HEIGHT),
        );
        let mut x = row_rect.left();
        let chip_top = row_rect.top();

        let fuzzy_width = widgets::chip_width(ui, "Fuzzy file names");
        let fuzzy_rect =
            Rect::from_min_size(Pos2::new(x, chip_top), Vec2::new(fuzzy_width, CHIP_HEIGHT));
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
        x += fuzzy_width + SPACE_2;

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

        let binary_width = widgets::chip_width(ui, "Exclude binary files");
        let binary_rect =
            Rect::from_min_size(Pos2::new(x, chip_top), Vec2::new(binary_width, CHIP_HEIGHT));
        let binary_response = widgets::toggle_chip(
            ui,
            binary_rect,
            "Exclude binary files",
            self.exclude_binary,
            true,
            palette,
            Some(
                "Skip files with a known binary extension (PDF, images, archives, \
                 Office documents, executables) or a NUL byte near the start when \
                 searching. Binary files stay visible but dimmed in Browse and \
                 still open with their default Windows action.",
            ),
        );
        if widgets::activated(ui, &binary_response) {
            self.exclude_binary = !self.exclude_binary;
        }
        x += binary_width + SPACE_2;

        if include_response.has_focus()
            || exclude_response.has_focus()
            || fuzzy_response.has_focus()
            || hidden_response.has_focus()
            || gitignore_response.has_focus()
            || binary_response.has_focus()
        {
            self.focus_region = FocusRegion::Filters;
        }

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
                .on_hover_text("Override with [Editor] Command in RipSaw.ini next to the app.");
        }
    }

    fn paint_summary(
        &self,
        ui: &mut Ui,
        rect: Rect,
        palette: &Palette,
        right_inset: f32,
        label: Option<(&str, bool)>,
    ) {
        let content_left = if let Some((label, active)) = label {
            let right = paint_pane_label(
                ui,
                rect.left() + SPACE_3,
                rect.center().y,
                label,
                active,
                palette,
            );
            right + SPACE_2
        } else {
            rect.left() + SPACE_3
        };
        let active = self.active.is_some();
        let text_left = content_left + if active { SPINNER_AREA_WIDTH } else { 0.0 };
        let max_width = (rect.right() - SPACE_3 - right_inset - text_left).max(0.0);
        let center_y = rect.center().y;
        let font = widgets::ui_font(FONT_SUMMARY);

        if active {
            let indicator_rect =
                Rect::from_center_size(Pos2::new(content_left + 7.0, center_y), Vec2::splat(14.0));
            widgets::paint_progress_indicator(ui, indicator_rect, palette.accent);
        }

        // A failed search start must not leave the previous query's summary
        // looking current. Keep the old results (and their summary) when any
        // are still visible; only replace the summary for an empty pane.
        if !active && self.rows.is_empty() && self.error.is_some() {
            let galley =
                widgets::truncated_galley(ui, "Search failed", &font, palette.danger, max_width);
            ui.painter().galley(
                Pos2::new(text_left, center_y - galley.size().y * 0.5),
                galley,
                palette.danger,
            );
            return;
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

    /// Messages currently shown in the bottom toast bar, in display order.
    fn active_callouts(&self) -> Vec<(CalloutKind, String)> {
        let mut callouts = Vec::new();
        if let Some(warning) = &self.settings_warning {
            callouts.push((CalloutKind::Warning, warning.clone()));
        }
        if let Some(error) = &self.error {
            callouts.push((CalloutKind::Error, error.clone()));
        }
        if self.browse_mode {
            if let Some(error) = &self.source.error {
                callouts.push((CalloutKind::Error, error.clone()));
            }
            if let Some(error) = &self.source.load_error {
                callouts.push((CalloutKind::Error, error.clone()));
            }
            if self.source.read_errors > 0 && !self.source.entries.is_empty() {
                callouts.push((
                    CalloutKind::Warning,
                    format!(
                        "{} items could not be read; the list may be incomplete.",
                        format_count(self.source.read_errors)
                    ),
                ));
            }
        }
        if self.destination_open {
            if let Some(error) = &self.destination.path_error {
                callouts.push((CalloutKind::Error, error.clone()));
            }
            if let Some(error) = &self.destination.error {
                callouts.push((CalloutKind::Error, error.clone()));
            }
            if let Some(error) = &self.destination.load_error {
                callouts.push((CalloutKind::Error, error.clone()));
            }
            if self.destination.read_errors > 0 && !self.destination.entries.is_empty() {
                callouts.push((
                    CalloutKind::Warning,
                    format!(
                        "Destination: {} items could not be read; the list may be incomplete.",
                        format_count(self.destination.read_errors)
                    ),
                ));
            }
        }
        for error in &self.file_op_errors {
            callouts.push((CalloutKind::Warning, error.clone()));
        }
        if let Some(notice) = &self.notice {
            callouts.push((CalloutKind::Notice, notice.clone()));
        }
        callouts
    }

    fn empty_state_data(&self) -> Option<SearchEmptyState> {
        if self.active.is_some() {
            return None;
        }
        // A search that never started outranks any summary left over from the
        // previous query. Otherwise an invalid pattern after a no-match search
        // would still claim "No matches" and keep the old summary above it.
        if self.error.is_some() {
            return Some(SearchEmptyState {
                title: "Search could not start".to_string(),
                detail: "Check the pattern, mode, or folder, then try again.".to_string(),
                hints: &[("Ctrl+F", "Edit pattern"), ("Ctrl+L", "Folder")],
            });
        }
        if let Some(summary) = &self.last_summary {
            if summary.hits > 0 {
                return None;
            }
            if summary.cancelled {
                return Some(SearchEmptyState {
                    title: "Search cancelled".to_string(),
                    detail: "The search stopped before any matches were found.".to_string(),
                    hints: &[("Enter", "Search again"), ("F1", "Shortcuts")],
                });
            }
            let detail = if summary.errors > 0 {
                format!(
                    "{} files could not be read. Try different text or broaden the search.",
                    format_count(summary.errors)
                )
            } else {
                "Try different text or broaden the folder or filters.".to_string()
            };
            return Some(SearchEmptyState {
                title: "No matches".to_string(),
                detail,
                hints: &[("Enter", "Search again"), ("Ctrl+Shift+F", "Filters")],
            });
        }
        Some(SearchEmptyState {
            title: "Find text across a folder".to_string(),
            detail: "Type a query, choose a folder, then press Enter.".to_string(),
            hints: &[("Enter", "Search"), ("F1", "Shortcuts")],
        })
    }

    fn render_empty_state(
        &self,
        ui: &mut Ui,
        palette: &Palette,
        title: &str,
        detail: &str,
        hints: &[(&str, &str)],
    ) {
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
                if !hints.is_empty() {
                    ui.add_space(SPACE_4);
                    let (_, key_rect) =
                        ui.allocate_space(Vec2::new(ui.available_width(), KEY_CAP_HEIGHT));
                    widgets::key_hint_row(
                        ui,
                        key_rect.center().x,
                        key_rect.center().y,
                        hints,
                        palette,
                    );
                }
            },
        );
    }

    fn render_source_browse(&mut self, ui: &mut Ui, palette: &Palette) -> PaneActions {
        let view = PaneUi {
            palette,
            exclude_binary: self.exclude_binary,
            active: self.active_pane == PaneId::Source,
            modal_open: self.any_modal_open(),
            filter_count: self.active_filter_count(),
            label: PaneId::Source.label(),
            path_editable: false,
            path_focus: None,
            show_chevron: true,
            destination_open: self.destination_open,
            chevron_tooltip: None,
            refresh_tooltip: "Rescan this folder (Ctrl+R)",
            up_tooltip: "Go to the parent folder (Alt+Up)",
        };
        self.source.render(ui, &view)
    }

    fn render_destination_pane(&mut self, ui: &mut Ui, palette: &Palette) -> PaneActions {
        let path_focus = self.focus_request.and_then(|request| {
            (request.field == FocusField::DestinationPath).then_some(request.placement)
        });
        let view = PaneUi {
            palette,
            exclude_binary: self.exclude_binary,
            active: self.active_pane == PaneId::Destination,
            modal_open: self.any_modal_open(),
            filter_count: self.destination_filter_count(),
            label: PaneId::Destination.label(),
            path_editable: true,
            path_focus,
            show_chevron: false,
            destination_open: self.destination_open,
            chevron_tooltip: None,
            refresh_tooltip: "Rescan the Destination folder (Ctrl+R)",
            up_tooltip: "Go to the parent folder (Alt+Up)",
        };
        self.destination.render(ui, &view)
    }

    fn toggle_destination(&mut self, ctx: &Context) {
        if self.destination_open {
            self.close_destination(ctx);
        } else {
            self.open_destination_pane(ctx);
        }
    }

    fn apply_pane_actions(&mut self, id: PaneId, mut actions: PaneActions, ctx: &Context) {
        if actions.path_focus_applied
            && self
                .focus_request
                .is_some_and(|request| request.field == FocusField::DestinationPath)
        {
            self.focus_request = None;
        }
        if let Some(text) = actions.typed_filter.take() {
            if id == PaneId::Source {
                self.file_name.push_str(&text);
                self.request_input_focus(FocusField::FileName, FocusPlacement::CaretEnd);
            }
        }
        if actions.commit_path && id == PaneId::Destination {
            self.commit_destination_path();
        }
        if actions.clear_filters {
            self.clear_browse_filters();
        }
        if actions.go_up {
            self.pane_go_up(id);
        }
        if actions.refresh {
            self.refresh_pane_now(id);
        }
        if actions.toggle_destination {
            self.toggle_destination(ctx);
        }
        if actions.focus_path {
            match id {
                PaneId::Source => {
                    self.source.focus_pending = false;
                    self.request_input_focus(FocusField::In, FocusPlacement::Keep);
                }
                PaneId::Destination => {
                    self.destination.focus_pending = false;
                    self.request_input_focus(FocusField::DestinationPath, FocusPlacement::Keep);
                }
            }
        }
        if actions.focus_list {
            match id {
                PaneId::Destination => {
                    self.destination.focus_pending = true;
                    self.focus_restore_pending = None;
                    ctx.memory_mut(|memory| memory.request_focus(destination_list_id()));
                }
                PaneId::Source => self.focus_visible_list(ctx),
            }
        }
        if let Some(activation) = actions.activate {
            self.activate_pane_path(id, &activation.path, activation.is_dir, activation.binary);
        }
    }

    fn render_central(&mut self, ui: &mut Ui) -> Option<Selection> {
        let palette = self.palette;
        let full = ui.max_rect();
        let width = full.width().max(0.0);
        let eased = 1.0 - (1.0 - self.destination_anim.clamp(0.0, 1.0)).powi(3);
        let dest_width = (width * 0.5 * eased).clamp(0.0, width);
        let show_dest = dest_width > 0.5;
        let source_width = (width - dest_width).max(0.0);
        let source_rect = Rect::from_min_max(
            full.min,
            Pos2::new(full.left() + source_width, full.bottom()),
        );
        let dest_rect =
            Rect::from_min_max(Pos2::new(full.left() + source_width, full.top()), full.max);

        if !self.any_modal_open() {
            let pressed = ui.input(|input| {
                input
                    .pointer
                    .primary_pressed()
                    .then(|| input.pointer.interact_pos())
                    .flatten()
            });
            if let Some(pos) = pressed {
                if show_dest && dest_rect.contains(pos) {
                    self.active_pane = PaneId::Destination;
                } else if source_rect.contains(pos) {
                    self.active_pane = PaneId::Source;
                }
            }
        }

        let open_selection = {
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(source_rect)
                    .layout(Layout::top_down(Align::Min))
                    .id_salt("source_pane_ui"),
            );
            child.set_clip_rect(source_rect.intersect(ui.clip_rect()));
            self.render_results(&mut child)
        };
        if show_dest {
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(dest_rect)
                    .layout(Layout::top_down(Align::Min))
                    .id_salt("destination_pane_ui"),
            );
            child.set_clip_rect(dest_rect.intersect(ui.clip_rect()));
            let actions = self.render_destination_pane(&mut child, &palette);
            let ctx = ui.ctx().clone();
            self.apply_pane_actions(PaneId::Destination, actions, &ctx);
        }

        let painter = ui.painter();
        let source_active = self.active_pane == PaneId::Source;
        painter.rect_stroke(
            source_rect.shrink(0.5),
            CornerRadius::same(0),
            Stroke::new(
                if source_active { 2.0 } else { HAIRLINE_WIDTH },
                if source_active {
                    palette.accent
                } else {
                    palette.border
                },
            ),
            StrokeKind::Inside,
        );
        if show_dest {
            let dest_active = self.active_pane == PaneId::Destination;
            painter.rect_stroke(
                dest_rect.shrink(0.5),
                CornerRadius::same(0),
                Stroke::new(
                    if dest_active { 2.0 } else { HAIRLINE_WIDTH },
                    if dest_active {
                        palette.accent
                    } else {
                        palette.border
                    },
                ),
                StrokeKind::Inside,
            );
            let seam_x = source_rect.right();
            painter.vline(
                seam_x,
                full.y_range(),
                Stroke::new(HAIRLINE_WIDTH, palette.accent),
            );
            for offset in 1..=5u8 {
                let alpha = 80u8.saturating_sub(offset * 13);
                let shadow = palette.app_bg.gamma_multiply(0.45);
                let color =
                    Color32::from_rgba_unmultiplied(shadow.r(), shadow.g(), shadow.b(), alpha);
                painter.vline(
                    seam_x - offset as f32,
                    full.y_range(),
                    Stroke::new(1.0_f32, color),
                );
            }
        }
        open_selection
    }

    fn render_results(&mut self, ui: &mut Ui) -> Option<Selection> {
        let palette = self.palette;
        let panel_rect = ui.max_rect();
        ui.painter().hline(
            panel_rect.x_range(),
            panel_rect.top(),
            Stroke::new(HAIRLINE_WIDTH, palette.border),
        );

        if self.browse_mode {
            let actions = self.render_source_browse(ui, &palette);
            let ctx = ui.ctx().clone();
            self.apply_pane_actions(PaneId::Source, actions, &ctx);
            return None;
        }
        let (_, summary_rect) = ui.allocate_space(Vec2::new(ui.available_width(), SUMMARY_HEIGHT));
        self.paint_summary(
            ui,
            summary_rect,
            &palette,
            SOURCE_SUMMARY_CHEVRON_INSET,
            self.destination_open
                .then_some((PaneId::Source.label(), self.active_pane == PaneId::Source)),
        );
        let chevron_rect = Rect::from_min_size(
            Pos2::new(
                summary_rect.right() - SPACE_3 - 24.0,
                summary_rect.center().y - CONTROL_HEIGHT * 0.5,
            ),
            Vec2::new(24.0, CONTROL_HEIGHT),
        );
        let chevron_tooltip = if self.destination_open {
            "Close destination pane (Ctrl+Left)"
        } else {
            "Open destination pane (Ctrl+Right)"
        };
        if destination_chevron(
            ui,
            chevron_rect,
            self.destination_open,
            &palette,
            chevron_tooltip,
        ) {
            let ctx = ui.ctx().clone();
            self.toggle_destination(&ctx);
        }
        ui.add_space(SPACE_1);

        let active = self.active.is_some();
        if self.rows.is_empty() {
            if !active {
                if let Some(state) = self.empty_state_data() {
                    self.render_empty_state(ui, &palette, &state.title, &state.detail, state.hints);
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

        // The list has one focusable hit target. Rows are click targets inside
        // it, so Tab treats the whole result list as one stop.
        let list_focus_id = results_list_id();
        let list_rect = ui.available_rect_before_wrap();
        let list_response = ui.interact(list_rect, list_focus_id, Sense::click());
        if list_response.clicked() {
            ui.memory_mut(|memory| memory.request_focus(list_focus_id));
        }
        list_response
            .widget_info(|| WidgetInfo::labeled(WidgetType::Other, true, "Search results"));
        let list_focused = list_response.has_focus();
        if list_focused {
            // Keep arrow keys and Esc with the list instead of letting egui
            // move focus to a neighboring control.
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    list_focus_id,
                    EventFilter {
                        vertical_arrows: true,
                        horizontal_arrows: true,
                        escape: true,
                        ..Default::default()
                    },
                );
            });
        }
        let gained_focus = list_response.gained_focus();
        let mut open_request = None;
        let mut scroll_to_row = None;
        if list_focused && !self.any_modal_open() {
            let page_rows = ((available_height / row_height).floor() as usize).max(1);
            let (open, scroll) = self.handle_result_list_keys(ui, page_rows, gained_focus);
            open_request = open;
            scroll_to_row = scroll;
        }

        let files = &self.files;
        let folded = &self.folded;
        let rows = &self.rows;
        let line_cache = &mut self.result_line_cache;
        let root = self.result_root.as_deref();
        let mut selection = self.selection;
        let mut selection_row = self.selection_row;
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
                    if let Some(target) = scroll_to_row {
                        let y = ui.max_rect().top()
                            + (target as isize - range.start as isize) as f32 * row_height;
                        ui.scroll_to_rect(
                            Rect::from_min_size(
                                Pos2::new(ui.max_rect().left(), y),
                                Vec2::new(ui.max_rect().width(), row_height),
                            ),
                            None,
                        );
                    }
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
                            line_cache,
                            &mut selection,
                            &mut selection_row,
                            &mut open_request,
                            &mut fold_request,
                            list_focus_id,
                            list_focused,
                        );
                    }
                },
            );
        });
        self.selection = selection;
        self.selection_row = selection_row;
        if let Some(file_index) = fold_request {
            self.toggle_file_fold(file_index);
        }
        open_request
    }
}

impl eframe::App for RipSawApp {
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
        self.sync_active_from_focus(ctx);
        self.apply_pending_focus_restore(ctx);
        self.handle_global_shortcuts(ctx);
        self.tick_destination_animation(ctx);
        self.handle_list_tab(ctx);
        let window_focused = ctx.input(|input| input.focused);
        let focus_gained = window_focused && !self.window_focused;
        self.window_focused = window_focused;
        #[cfg(feature = "perf-instrument")]
        let perf_poll_started = Instant::now();
        self.poll_search();
        self.poll_browse();
        self.poll_file_op();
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
        // the remaining Esc priority is handled after the controls render.
        self.handle_escape(ctx);
        if actions.cancel_search {
            self.cancel_active();
        }
        if !self.browse_mode && self.pattern.is_empty() {
            self.enter_browse_mode();
        }
        if self.browse_mode && (actions.commit_root || actions.root_picked) {
            self.commit_browse_root();
        }
        if actions.open_selected {
            if self.browse_mode {
                self.open_browse_selection();
            } else if let Some(selection) = self.selection {
                self.open_selection(selection);
            }
        }
        if actions.start_search {
            self.start_search();
        }
        if focus_gained {
            if self.browse_mode {
                self.refresh_browse_now();
            }
            if self.destination_open {
                self.refresh_pane_now(PaneId::Destination);
            }
        }
        if !self.any_modal_open() {
            self.handle_browse_shortcuts(ctx);
        }
        if !self.browse_mode {
            self.source.pending_filter = None;
        }
        self.sync_browse_filters(ctx, Instant::now());

        let callouts = self.active_callouts();
        if !callouts.is_empty() {
            let palette = self.palette;
            egui::TopBottomPanel::bottom("message_bar")
                .resizable(false)
                .frame(
                    egui::Frame::new()
                        .fill(palette.panel_bg)
                        .inner_margin(Margin::same(0)),
                )
                .show(ctx, |ui| {
                    ui.painter().hline(
                        ui.max_rect().x_range(),
                        ui.max_rect().top(),
                        Stroke::new(HAIRLINE_WIDTH, palette.border),
                    );
                    for (kind, text) in &callouts {
                        paint_callout(ui, *kind, text, &palette);
                    }
                });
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
                open_request = self.render_central(ui);
            });
        let preferences_was_open = self.preferences_open;
        self.render_preferences_window(ctx);
        if preferences_was_open && !self.preferences_open {
            self.preferences_focus_pending = false;
            self.restore_preferences_return_focus(ctx);
        }
        self.render_shortcuts_window(ctx);
        self.render_file_op_dialogs(ctx);
        if let Some(id) = self.deferred_list_focus.take() {
            ctx.memory_mut(|memory| memory.request_focus(id));
        }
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

        if self.active.is_some()
            || (self.browse_mode
                && (self.source.pending.is_some() || self.source.pending_filter.is_some()))
            || self.destination.pending.is_some()
            || self.destination.pending_filter.is_some()
            || self.file_op_running.is_some()
            || (self.destination_anim > 0.0) != self.destination_open
        {
            ctx.request_repaint_after(PROGRESS_REPAINT_INTERVAL);
        }

        #[cfg(feature = "perf-instrument")]
        {
            let hold_ms = crate::perf::env_u64("RIPSAW_PERF_HOLD_MS").unwrap_or(0);
            if self.active.is_none() {
                if let Some(done_at) = self.perf_done_at {
                    if done_at.elapsed() < Duration::from_millis(hold_ms) {
                        ctx.request_repaint_after(Duration::from_millis(16));
                    } else if crate::perf::env_flag("RIPSAW_PERF_EXIT") {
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
                let combo = egui::ComboBox::from_id_salt("appearance_theme")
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
                // egui's ComboBox does not paint the app's focus ring. Mark the
                // first keyboard stop explicitly so the dialog's initial focus
                // is visible, not just functional.
                if data.focus_initial {
                    combo.response.request_focus();
                }
                if data.focus_initial || combo.response.has_focus() {
                    widgets::paint_focus_ring(ui, combo.response.rect, RADIUS_CONTROL, &palette);
                }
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
                RichText::new("Configure [Editor] Command in RipSaw.ini next to the app.")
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
                let shortcuts = widgets::sized_button(
                    ui,
                    "Keyboard shortcuts",
                    ButtonRole::Secondary,
                    true,
                    &palette,
                    Some("Show all keyboard shortcuts (F1)"),
                );
                if widgets::activated(ui, &shortcuts) {
                    actions.open_shortcuts = true;
                }
            });
        });
    if actions.close_requested {
        *open = false;
    }
    actions
}

fn shortcut_section(ui: &mut Ui, title: &str, rows: &[(&str, &str)], palette: &Palette) {
    ui.label(
        RichText::new(title)
            .font(widgets::ui_font(FONT_SMALL))
            .color(palette.muted),
    );
    egui::Grid::new(("shortcuts_grid", title))
        .num_columns(2)
        .spacing([SPACE_2, 2.0])
        .show(ui, |ui| {
            for (keys, action) in rows {
                ui.label(
                    RichText::new(*keys)
                        .font(FontId::monospace(FONT_SMALL))
                        .color(palette.text_strong),
                );
                ui.label(
                    RichText::new(*action)
                        .font(widgets::ui_font(FONT_SMALL))
                        .color(palette.text),
                );
                ui.end_row();
            }
        });
    ui.add_space(SPACE_1);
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

/// Classify a Browse entry by its filename extension. Classification is
/// deliberately presentation-only: it never changes filtering or search scope.
fn file_op_modal_frame(palette: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(palette.panel_bg)
        .stroke(Stroke::new(HAIRLINE_WIDTH, palette.border))
        .corner_radius(CornerRadius::same(RADIUS_CONTAINER))
        .inner_margin(Margin::same(SPACE_3 as i8))
        .shadow(egui::epaint::Shadow::NONE)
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
            top: SPACE_1 as i8,
            bottom: SPACE_1 as i8,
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
    line_cache: &mut ResultLineCache,
    selection: &mut Option<Selection>,
    selection_row: &mut Option<usize>,
    open_request: &mut Option<Selection>,
    fold_request: &mut Option<usize>,
    list_focus_id: Id,
    list_focused: bool,
) {
    ui.push_id(row_index, |ui| {
        let row_selection = row.selection();
        let selectable = row_selection.is_some();
        // Rows are pointer targets inside a single focusable list. Making each
        // row focusable would turn Tab into a walk through every visible row.
        let sense = if selectable {
            Sense::click() - Sense::focusable_noninteractive()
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
            if list_focused {
                widgets::paint_focus_ring(ui, rect, RADIUS_ROW, &palette);
            }
        } else if selectable && response.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(RADIUS_ROW), palette.hover_bg);
        }
        if let Some(selected_row) = row_selection {
            if response.clicked() {
                *selection = Some(selected_row);
                *selection_row = Some(row_index);
                ui.memory_mut(|memory| memory.request_focus(list_focus_id));
                if let RowRef::Header(file_index) = row {
                    *fold_request = Some(file_index);
                }
            }
            if response.double_clicked() {
                *selection = Some(selected_row);
                *selection_row = Some(row_index);
                ui.memory_mut(|memory| memory.request_focus(list_focus_id));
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

                            let text_color = if line.is_match {
                                palette.text
                            } else {
                                palette.context_text
                            };
                            let text_left =
                                rect.left() + RESULT_SIDE_PAD + gutter_width + GUTTER_TEXT_GAP;
                            let max_text_width =
                                (rect.right() - RESULT_SIDE_PAD - text_left).max(0.0);
                            let max_columns = result_line_column_budget(max_text_width, char_width);
                            let galley = line_cache.galley(
                                LineLayoutKey::new(
                                    line,
                                    code_font,
                                    text_color,
                                    palette.match_fg,
                                    palette.match_bg,
                                    max_columns,
                                ),
                                || {
                                    let (display, spans) = prepare_line_display(
                                        &line.text,
                                        &line.spans,
                                        4,
                                        max_columns,
                                    );
                                    let job = code_layout_job(
                                        &display,
                                        &spans,
                                        code_font,
                                        text_color,
                                        palette.match_fg,
                                        palette.match_bg,
                                    );
                                    ui.fonts(|fonts| fonts.layout_job(job))
                                },
                            );
                            let text_pos = Pos2::new(text_left, center_y - galley.size().y * 0.5);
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

/// Convert one display column budget to a bound on layout work. The budget is
/// the viewport width in monospace cells plus a small overshoot so glyph-width
/// variation does not cause premature trimming.
fn result_line_column_budget(max_width: f32, char_width: f32) -> usize {
    if !char_width.is_finite() || char_width <= 0.0 {
        return 512;
    }
    let visible = (max_width.max(0.0) / char_width).ceil();
    let visible = if visible.is_finite() {
        visible.max(0.0) as usize
    } else {
        0
    };
    visible.saturating_add(RESULT_LINE_TRIM_OVERSHOOT)
}

/// Prepare a result line for layout without expanding more of it than the
/// viewport can show.
///
/// The returned text has tabs expanded using columns counted from the start of
/// the original line, is cut after at most `max_columns` display columns (plus
/// any expansion needed to finish the last consumed character), and gains an
/// ellipsis when the original line continues. Match spans are clipped to the
/// kept prefix and remapped into the returned text. When the kept prefix has no
/// tabs, the byte-to-column map is not allocated at all.
fn prepare_line_display(
    text: &str,
    spans: &[std::ops::Range<usize>],
    tab_width: usize,
    max_columns: usize,
) -> (String, Vec<std::ops::Range<usize>>) {
    let tab_width = tab_width.max(1);
    let capacity = text
        .len()
        .min(max_columns.saturating_mul(4).saturating_add(tab_width));
    let mut out = String::with_capacity(capacity);
    let mut column = 0usize;
    let mut consumed_end = 0usize;
    let mut truncated = false;
    // Byte-boundary map from the original line into `out`. It is created lazily
    // at the first tab because everything before then maps byte-for-byte, and
    // it only ever covers the kept prefix.
    let mut byte_map: Option<Vec<usize>> = None;

    for (index, ch) in text.char_indices() {
        if column >= max_columns {
            truncated = true;
            break;
        }
        if ch == '\t' && byte_map.is_none() {
            byte_map = Some((0..=index).collect());
        }
        let out_start = out.len();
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
        let out_end = out.len();
        if let Some(map) = byte_map.as_mut() {
            let start = index + 1;
            let end = index + ch.len_utf8();
            for _ in start..end {
                map.push(out_start);
            }
            map.push(out_end);
        }
        consumed_end = index + ch.len_utf8();
    }
    if truncated {
        out.push('…');
    }

    let mut mapped = Vec::with_capacity(spans.len());
    let kept = consumed_end;
    if let Some(map) = byte_map {
        for span in spans {
            let start = map[span.start.min(kept)];
            let end = map[span.end.min(kept)];
            if start < end {
                mapped.push(start..end);
            }
        }
    } else {
        for span in spans {
            let start = span.start.min(kept);
            let end = span.end.min(kept);
            if start < end {
                mapped.push(start..end);
            }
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
    use std::fs;
    use std::time::UNIX_EPOCH;

    use rg_search_core::BrowseEntry;

    #[test]
    fn selectable_row_movement_skips_non_selectable_rows() {
        let line = |file, block, line| RowRef::Line { file, block, line };
        let rows = vec![
            RowRef::Spacer,
            RowRef::Header(0),
            line(0, 0, 0),
            RowRef::Gap,
            line(0, 1, 0),
            RowRef::Spacer,
            RowRef::Header(1),
            line(1, 0, 0),
        ];
        assert_eq!(first_selectable_row(&rows), Some(1));
        assert_eq!(last_selectable_row(&rows), Some(7));
        assert_eq!(next_selectable_row(&rows, 1), Some(2));
        assert_eq!(next_selectable_row(&rows, 3), Some(4));
        assert_eq!(previous_selectable_row(&rows, 2), Some(1));
        assert_eq!(previous_selectable_row(&rows, 1), None);
        assert_eq!(step_selectable_row(&rows, 1, 10, true), 7);
        assert_eq!(step_selectable_row(&rows, 7, 2, false), 4);
    }

    #[test]
    fn tab_expansion_remaps_match_spans() {
        let spans: Vec<_> = std::iter::once(1..7).collect();
        let (display, mapped) = prepare_line_display("\tneedle", &spans, 4, usize::MAX);
        assert_eq!(display, "    needle");
        assert_eq!(mapped, vec![4..10]);

        let spans: Vec<_> = std::iter::once(3..9).collect();
        let (display, mapped) = prepare_line_display("ab\tneedle", &spans, 4, usize::MAX);
        assert_eq!(display, "ab  needle");
        assert_eq!(mapped, vec![4..10]);
    }

    #[test]
    fn long_lines_trim_to_column_budget_and_clip_spans() {
        let (display, mapped) = prepare_line_display("0123456789abcdef", &[8..14], 4, 10);
        assert_eq!(display, "0123456789…");
        assert_eq!(mapped, vec![8..10]);

        let (display, mapped) = prepare_line_display("\tABCDEFGHIJ", &[1..6], 4, 8);
        assert_eq!(display, "    ABCD…");
        assert_eq!(mapped, vec![4..8]);

        let (display, mapped) = prepare_line_display("abcdef", &[1..3], 4, 6);
        assert_eq!(display, "abcdef");
        assert_eq!(mapped, vec![1..3]);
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
        assert_eq!(
            count_active_filters("", false, "", "", false, true, true),
            0
        );
        assert_eq!(
            count_active_filters("   ", false, "  ", "", false, true, true),
            0
        );
        assert_eq!(
            count_active_filters("*.rs", true, "*.toml", "target", true, false, false),
            7
        );
        assert_eq!(
            count_active_filters("", true, "", "target", false, true, true),
            2
        );
        assert_eq!(
            count_active_filters("", false, "", "", false, true, false),
            1
        );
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
                r"C:\Users\Example\AppData\Local\RipSaw\RipSaw.history.ini".to_owned(),
            ),
            history_count: 12,
            appearance_selection: ThemeSelection::System,
            theme_choices: themes::theme_choices(&[]),
            theme_count: 0,
            theme_folders_text: "C:\\themes\nC:\\Users\\Example\\AppData\\Local\\RipSaw\\themes"
                .to_owned(),
            focus_initial: false,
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

    fn browse_entry(
        name: &str,
        is_dir: bool,
        modified_secs: Option<u64>,
        size: Option<u64>,
    ) -> BrowseEntry {
        BrowseEntry {
            path: PathBuf::from(name),
            name: name.to_string(),
            is_dir,
            binary: false,
            modified: modified_secs.map(|secs| UNIX_EPOCH + Duration::from_secs(secs)),
            size,
        }
    }

    #[test]
    fn browse_sort_keeps_folders_first_and_defaults_to_newest_modified() {
        let mut entries = vec![
            browse_entry("alpha", true, Some(10), None),
            browse_entry("beta.txt", false, Some(5), Some(10)),
            browse_entry("delta", true, Some(30), None),
            browse_entry("gamma.txt", false, Some(20), Some(30)),
            browse_entry("no-time.txt", false, None, Some(5)),
        ];
        sort_browse_entries(&mut entries, BrowseSort::default());
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["delta", "alpha", "gamma.txt", "beta.txt", "no-time.txt"]
        );
    }

    #[test]
    fn browse_sort_cycles_headers_with_natural_names_and_sizes() {
        let mut sort = BrowseSort::default();
        assert_eq!(sort.header_text(BrowseColumn::Modified), "Modified ↓");
        sort.header_clicked(BrowseColumn::Modified);
        assert_eq!(sort.header_text(BrowseColumn::Modified), "Modified ↑");
        sort.header_clicked(BrowseColumn::Name);
        assert!(!sort.descending);
        assert_eq!(sort.header_text(BrowseColumn::Name), "Name ↑");
        sort.header_clicked(BrowseColumn::Name);
        assert!(sort.descending);
        sort.header_clicked(BrowseColumn::Size);
        assert!(sort.descending);
        sort.header_clicked(BrowseColumn::Type);
        assert!(!sort.descending);
        assert_eq!(sort.header_text(BrowseColumn::Type), "Type ↑");

        let mut entries = vec![
            browse_entry("file10.txt", false, Some(1), Some(10)),
            browse_entry("file2.txt", false, Some(1), Some(20)),
            browse_entry("File1.txt", false, Some(1), Some(30)),
        ];
        sort = BrowseSort {
            column: BrowseColumn::Name,
            descending: false,
        };
        sort_browse_entries(&mut entries, sort);
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["File1.txt", "file2.txt", "file10.txt"]);

        sort = BrowseSort {
            column: BrowseColumn::Size,
            descending: true,
        };
        sort_browse_entries(&mut entries, sort);
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec!["File1.txt", "file2.txt", "file10.txt"]);
    }

    #[test]
    fn browse_binary_rows_are_dimmed_only_while_excluded_from_search() {
        let mut binary = browse_entry("book.pdf", false, Some(1), Some(10));
        binary.binary = true;
        let text = browse_entry("notes.txt", false, Some(1), Some(10));

        assert!(browse_entry_dimmed(&binary, true));
        assert!(!browse_entry_dimmed(&binary, false));
        assert!(!browse_entry_dimmed(&text, true));
    }

    #[test]
    fn browse_tooltip_dismisses_after_the_pointer_rests() {
        let ctx = egui::Context::default();
        theme::configure(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(480.0, 320.0));
        let row = Rect::from_min_size(Pos2::new(40.0, 60.0), Vec2::new(240.0, BROWSE_ROW_HEIGHT));
        let row_id = Id::new("browse_tooltip_test_row");
        let tooltip_layer = egui::LayerId::new(
            egui::Order::Tooltip,
            egui::containers::popup::tooltip_id(row_id, 0),
        );
        let mut time = 0.0_f64;
        let mut pump = |events: Vec<egui::Event>, advance: f64| {
            time += advance;
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let response = ui.interact(row, row_id, Sense::click());
                    let _ = show_browse_row_tooltip(ui, response, "C:\\folder\\file.txt");
                });
            });
            ctx.memory(|memory| memory.areas().visible_last_frame(&tooltip_layer))
        };

        let step = 1.0 / 60.0;
        for i in 0..8 {
            let x = row.left() + 10.0 + i as f32 * 2.0;
            let open = pump(
                vec![egui::Event::PointerMoved(Pos2::new(x, row.center().y))],
                step,
            );
            assert!(!open, "tooltip must not show while the pointer is moving");
        }

        let mut appeared = false;
        let mut dismissed = false;
        for _ in 0..300 {
            let open = pump(Vec::new(), step);
            if open {
                appeared = true;
            } else if appeared {
                dismissed = true;
                break;
            }
        }
        assert!(appeared, "resting on a row should show the tooltip");
        assert!(
            dismissed,
            "resting without moving should dismiss the tooltip"
        );

        let x = row.center().x;
        let _ = pump(
            vec![egui::Event::PointerMoved(Pos2::new(x, row.center().y))],
            step,
        );
        let mut reappeared = false;
        for _ in 0..90 {
            if pump(Vec::new(), step) {
                reappeared = true;
                break;
            }
        }
        assert!(
            reappeared,
            "moving the pointer again should show the tooltip"
        );
    }

    #[test]
    fn browse_file_categories_cover_common_types_and_special_names() {
        assert_eq!(file_category("src", true), FileCategory::Folder);
        assert_eq!(file_category("Dockerfile", false), FileCategory::Code);
        assert_eq!(file_category("main.RS", false), FileCategory::Code);
        assert_eq!(file_category("Makefile", false), FileCategory::Code);
        assert_eq!(file_category("README.md", false), FileCategory::Document);
        assert_eq!(file_category("LICENSE", false), FileCategory::Document);
        assert_eq!(file_category("photo.PNG", false), FileCategory::Image);
        assert_eq!(file_category("song.flac", false), FileCategory::Media);
        assert_eq!(file_category("bundle.tar.gz", false), FileCategory::Archive);
        assert_eq!(file_category("Cargo.toml", false), FileCategory::Data);
        assert_eq!(file_category(".gitignore", false), FileCategory::Data);
        assert_eq!(file_category("app.exe", false), FileCategory::Executable);
        assert_eq!(file_category("mystery", false), FileCategory::Other);
    }

    #[test]
    fn browse_type_sort_groups_files_by_category_then_name() {
        let mut entries = vec![
            browse_entry("docs", true, Some(1), None),
            browse_entry("notes.txt", false, Some(1), Some(1)),
            browse_entry("main.rs", false, Some(1), Some(1)),
            browse_entry("photo.png", false, Some(1), Some(1)),
            browse_entry("README.md", false, Some(1), Some(1)),
            browse_entry("archive.zip", false, Some(1), Some(1)),
            browse_entry("app.exe", false, Some(1), Some(1)),
            browse_entry("mystery.dat", false, Some(1), Some(1)),
            browse_entry("Makefile", false, Some(1), Some(1)),
        ];
        sort_browse_entries(
            &mut entries,
            BrowseSort {
                column: BrowseColumn::Type,
                descending: false,
            },
        );
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "docs",
                "main.rs",
                "Makefile",
                "notes.txt",
                "README.md",
                "photo.png",
                "archive.zip",
                "mystery.dat",
                "app.exe",
            ]
        );
    }

    #[test]
    fn browse_counts_and_sizes_are_human_readable() {
        assert_eq!(format_browse_counts(0, 0), "0 folders · 0 files");
        assert_eq!(format_browse_counts(1, 1), "1 folder · 1 file");
        assert_eq!(format_browse_counts(1234, 2), "1,234 folders · 2 files");
        assert_eq!(format_browse_size(0), "0 B");
        assert_eq!(format_browse_size(1023), "1023 B");
        assert_eq!(format_browse_size(1024), "1.0 KB");
        assert_eq!(format_browse_size(1536), "1.5 KB");
        assert_eq!(format_browse_size(1024 * 1024), "1.0 MB");
        assert_eq!(format_browse_size(1024 * 1024 * 1024), "1.0 GB");
    }

    #[cfg(windows)]
    #[test]
    fn browse_modified_time_is_local_numeric_and_handles_missing_times() {
        assert_eq!(format_browse_modified(None), "—");
        let formatted =
            format_browse_modified(Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)));
        assert_eq!(formatted.len(), 16, "{formatted}");
        assert_eq!(&formatted[4..5], "-");
        assert_eq!(&formatted[7..8], "-");
        assert_eq!(&formatted[10..11], " ");
        assert_eq!(&formatted[13..14], ":");
        assert!(formatted.chars().filter(|ch| ch.is_ascii_digit()).count() == 12);
    }

    #[cfg(windows)]
    fn test_browse_app(root: &Path) -> (egui::Context, eframe::Frame, RipSawApp) {
        let ctx = egui::Context::default();
        let cc = eframe::CreationContext::_new_kittest(ctx.clone());
        let startup = Startup {
            root: root.display().to_string(),
            pattern: String::new(),
            auto_start: false,
            editor: None,
            warning: None,
        };
        let mut app = RipSawApp::new(&cc, startup);
        app.history_path = None;
        (ctx, eframe::Frame::_new_kittest(), app)
    }

    #[cfg(windows)]
    fn pump_test_frame(
        ctx: &egui::Context,
        app: &mut RipSawApp,
        frame: &mut eframe::Frame,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100.0, 720.0))),
            events,
            ..Default::default()
        };
        ctx.run(input, |ctx| {
            eframe::App::update(app, ctx, frame);
        })
    }

    #[cfg(windows)]
    fn wait_for_test_browse(ctx: &egui::Context, app: &mut RipSawApp, frame: &mut eframe::Frame) {
        for _ in 0..400 {
            pump_test_frame(ctx, app, frame, Vec::new());
            if app.source.loaded && app.source.pending.is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("browse listing did not finish");
    }

    #[cfg(windows)]
    fn wait_for_test_destination(
        ctx: &egui::Context,
        app: &mut RipSawApp,
        frame: &mut eframe::Frame,
    ) {
        for _ in 0..400 {
            pump_test_frame(ctx, app, frame, Vec::new());
            if app.destination.loaded && app.destination.pending.is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("destination listing did not finish");
    }

    #[cfg(windows)]
    fn test_key(key: Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[cfg(windows)]
    fn test_key_release(key: Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers,
        }
    }

    #[cfg(windows)]
    fn command_modifiers() -> egui::Modifiers {
        egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        }
    }

    #[cfg(windows)]
    fn command_shift_modifiers() -> egui::Modifiers {
        egui::Modifiers {
            ctrl: true,
            command: true,
            shift: true,
            ..Default::default()
        }
    }

    #[cfg(windows)]
    fn pump_test_frame_with_modifiers(
        ctx: &egui::Context,
        app: &mut RipSawApp,
        frame: &mut eframe::Frame,
        events: Vec<egui::Event>,
        modifiers: egui::Modifiers,
    ) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100.0, 720.0))),
            modifiers,
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            eframe::App::update(app, ctx, frame);
        });
    }

    #[cfg(windows)]
    fn wait_for_test_search(ctx: &egui::Context, app: &mut RipSawApp, frame: &mut eframe::Frame) {
        for _ in 0..800 {
            pump_test_frame(ctx, app, frame, Vec::new());
            if app.active.is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("search did not finish");
    }

    #[cfg(windows)]
    #[test]
    fn browse_list_is_keyboard_navigable_from_file_name() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "a").unwrap();
        fs::write(dir.path().join("beta.txt"), "b").unwrap();
        fs::write(dir.path().join("gamma.txt"), "c").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        assert!(
            ctx.memory(|memory| memory.has_focus(widgets::text_field_id("file_name"))),
            "File name should be focused at startup"
        );
        let first = app.source.entries[0].path.clone();
        let second = app.source.entries[1].path.clone();

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        assert!(ctx.memory(|memory| memory.has_focus(browse_list_id())));
        assert_eq!(
            app.source.selection,
            Some(first.clone()),
            "Down must enter the list without advancing past the first row"
        );

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        assert_eq!(app.source.selection, Some(second));

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowUp, egui::Modifiers::NONE)],
        );
        assert_eq!(app.source.selection, Some(first));

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowUp, egui::Modifiers::NONE)],
        );
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("root"))));
    }

    #[cfg(windows)]
    fn copied_texts(output: &egui::FullOutput) -> Vec<String> {
        output
            .platform_output
            .commands
            .iter()
            .filter_map(|command| match command {
                egui::OutputCommand::CopyText(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[cfg(windows)]
    #[test]
    fn ctrl_c_copies_the_selected_browse_row_full_path() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "a").unwrap();
        fs::write(dir.path().join("beta.txt"), "b").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        assert!(ctx.memory(|memory| memory.has_focus(browse_list_id())));
        let selected = app
            .source
            .selection
            .clone()
            .expect("a row should be selected");
        assert!(selected.starts_with(dir.path()));

        let output = pump_test_frame(&ctx, &mut app, &mut frame, vec![egui::Event::Copy]);
        assert_eq!(
            copied_texts(&output),
            vec![selected.display().to_string()],
            "Ctrl+C must copy the selected row's full path"
        );

        // A second Ctrl+C still copies, and the list keeps its selection.
        let output = pump_test_frame(&ctx, &mut app, &mut frame, vec![egui::Event::Copy]);
        assert_eq!(copied_texts(&output), vec![selected.display().to_string()]);
        assert_eq!(app.source.selection, Some(selected));
    }

    #[cfg(windows)]
    #[test]
    fn ctrl_c_copies_the_selected_search_result_full_path() {
        let dir = tempfile::tempdir().unwrap();
        let hit = dir.path().join("alpha.txt");
        fs::write(&hit, "needle here\n").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        app.pattern = "needle".to_string();
        app.start_search();
        wait_for_test_search(&ctx, &mut app, &mut frame);
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        assert!(ctx.memory(|memory| memory.has_focus(results_list_id())));
        assert!(matches!(app.selection, Some(Selection::Header(_))));

        let output = pump_test_frame(&ctx, &mut app, &mut frame, vec![egui::Event::Copy]);
        assert_eq!(
            copied_texts(&output),
            vec![hit.display().to_string()],
            "Ctrl+C must copy the selected result file's full path"
        );
    }

    #[cfg(windows)]
    #[test]
    fn browse_keyboard_reaches_excluded_binary_rows() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("book.pdf"), b"%PDF-1.7").unwrap();
        fs::write(dir.path().join("notes.txt"), "plain text").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        app.source.sort = BrowseSort {
            column: BrowseColumn::Name,
            descending: false,
        };
        app.sort_browse_entries();
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());

        let pdf = app
            .source
            .entries
            .iter()
            .find(|entry| entry.name == "book.pdf")
            .unwrap()
            .clone();
        let text = app
            .source
            .entries
            .iter()
            .find(|entry| entry.name == "notes.txt")
            .unwrap()
            .clone();
        assert!(pdf.binary);
        assert!(!text.binary);
        assert_eq!(app.source.entries.first().unwrap().name, "book.pdf");

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        assert_eq!(
            app.source.selection,
            Some(pdf.path.clone()),
            "dimmed binary rows must remain reachable so Enter can run their default action"
        );
    }

    #[cfg(windows)]
    #[test]
    fn browse_enter_on_text_file_uses_the_configured_editor() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("notes.txt"), "plain text").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        app.editor = Some(
            ResolvedEditor::from_template(r"C:\definitely-missing\missing-editor.exe").unwrap(),
        );
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Enter, egui::Modifiers::NONE)],
        );
        assert!(
            app.error
                .as_deref()
                .is_some_and(|message| message.contains("Could not start")),
            "text files in Browse should open in the configured editor: {:?}",
            app.error
        );
    }

    #[cfg(windows)]
    #[test]
    fn browse_right_and_left_navigate_and_keep_list_focus() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("beta");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("inside.txt"), "inside").unwrap();
        fs::write(dir.path().join("root.txt"), "root").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        assert_eq!(
            app.source.entries.first().map(|entry| entry.name.as_str()),
            Some("beta")
        );
        assert_eq!(
            app.source.selection,
            Some(app.source.entries[0].path.clone())
        );

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, egui::Modifiers::NONE)],
        );
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        assert_eq!(app.source.root, Some(folder));
        assert!(ctx.memory(|memory| memory.has_focus(browse_list_id())));
        assert_eq!(
            app.source.selection,
            app.source.entries.first().map(|entry| entry.path.clone())
        );

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowLeft, egui::Modifiers::NONE)],
        );
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        assert_eq!(app.source.root, Some(dir.path().to_path_buf()));
        assert!(ctx.memory(|memory| memory.has_focus(browse_list_id())));
        assert_eq!(
            app.source.selection,
            app.source.entries.first().map(|entry| entry.path.clone())
        );

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Escape, egui::Modifiers::NONE)],
        );
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("root"))));
    }

    #[cfg(windows)]
    #[test]
    fn entering_an_empty_folder_returns_focus_to_in() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("empty")).unwrap();
        fs::write(dir.path().join("root.txt"), "root").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        let first = app.source.entries[0].clone();
        assert!(first.is_dir);
        assert_eq!(first.name, "empty");
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, egui::Modifiers::NONE)],
        );
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        assert!(app.source.entries.is_empty());
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("root"))));
    }

    #[cfg(windows)]
    #[test]
    fn browse_refresh_keeps_nearest_selection_when_the_item_disappears() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.rs"), "a").unwrap();
        fs::write(dir.path().join("b.txt"), "b").unwrap();
        fs::write(dir.path().join("c.txt"), "c").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        app.source.sort = BrowseSort {
            column: BrowseColumn::Name,
            descending: false,
        };
        app.sort_browse_entries();
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        let removed = dir.path().join("a.rs");
        assert_eq!(app.source.selection, Some(removed));

        app.file_name = "*.txt".to_string();
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        std::thread::sleep(Duration::from_millis(BROWSE_FILTER_DEBOUNCE_MS + 60));
        for _ in 0..400 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
            if app.source.pending.is_none() && app.source.pending_filter.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let names: Vec<&str> = app
            .source
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["b.txt", "c.txt"]);
        assert_eq!(
            app.source.selection,
            Some(dir.path().join("b.txt")),
            "the nearest surviving row should take the old index"
        );
    }

    #[cfg(windows)]
    #[test]
    fn typing_in_browse_list_filters_and_focuses_file_name() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "a").unwrap();
        fs::write(dir.path().join("beta.txt"), "b").unwrap();
        fs::create_dir(dir.path().join("alpine")).unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        assert_eq!(app.source.entries.len(), 3);
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![egui::Event::Text("alp".to_string())],
        );
        assert_eq!(app.file_name, "alp");
        assert_eq!(app.pattern, "", "typing in Browse must not edit Find");
        assert!(app.browse_mode);

        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("file_name"))));
        let state = eframe::egui::widgets::text_edit::TextEditState::load(
            &ctx,
            widgets::text_field_id("file_name"),
        )
        .expect("File name should have persisted edit state");
        let range = state
            .cursor
            .char_range()
            .expect("File name should have a caret");
        assert_eq!(range.primary.index, 3);
        assert_eq!(range.secondary.index, 3);

        std::thread::sleep(Duration::from_millis(BROWSE_FILTER_DEBOUNCE_MS + 60));
        for _ in 0..400 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
            if app.source.pending.is_none() && app.source.pending_filter.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let names: Vec<&str> = app
            .source
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["alpine", "alpha.txt"]);
    }

    #[cfg(windows)]
    #[test]
    fn search_results_navigate_fold_and_return_to_find() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("alpha.txt"),
            "needle first\nneedle second\n",
        )
        .unwrap();
        fs::write(dir.path().join("beta.txt"), "needle too\n").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        app.pattern = "needle".to_string();
        app.start_search();
        wait_for_test_search(&ctx, &mut app, &mut frame);
        assert!(
            app.rows.len() > 2,
            "search should produce rows: {:?}",
            app.rows
        );
        assert!(matches!(app.rows[0], RowRef::Header(_)));
        assert!(matches!(app.rows[1], RowRef::Line { .. }));
        let header = app.rows[0].selection().unwrap();
        let first_line = app.rows[1].selection().unwrap();

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        assert!(ctx.memory(|memory| memory.has_focus(results_list_id())));
        assert_eq!(app.selection, Some(header));

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        assert_eq!(app.selection, Some(first_line));

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowUp, egui::Modifiers::NONE)],
        );
        assert_eq!(app.selection, Some(header));

        let rows_before_fold = app.rows.len();
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Space, egui::Modifiers::NONE)],
        );
        assert!(app.rows.len() < rows_before_fold);
        assert_eq!(app.selection, Some(header));

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, egui::Modifiers::NONE)],
        );
        assert_eq!(app.rows.len(), rows_before_fold);
        assert_eq!(app.selection, Some(header));

        // Release the first Right so the next press is a fresh key event rather
        // than egui's auto-repeat of the first one.
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key_release(Key::ArrowRight, egui::Modifiers::NONE)],
        );
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, egui::Modifiers::NONE)],
        );
        assert_eq!(app.selection, Some(first_line));

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowLeft, egui::Modifiers::NONE)],
        );
        assert_eq!(app.selection, Some(header));

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowUp, egui::Modifiers::NONE)],
        );
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("find"))));
    }

    #[cfg(windows)]
    #[test]
    fn enter_in_find_starts_search_keeps_focus_and_down_enters_results() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "needle\n").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        app.pattern = "needle".to_string();
        let command = command_modifiers();
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F, command)],
            command,
        );
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("find"))));

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Enter, egui::Modifiers::NONE)],
        );
        assert!(
            ctx.memory(|memory| memory.has_focus(widgets::text_field_id("find"))),
            "Enter runs the search but must not drop Find's focus"
        );
        wait_for_test_search(&ctx, &mut app, &mut frame);
        assert!(!app.rows.is_empty());
        assert!(
            ctx.memory(|memory| memory.has_focus(widgets::text_field_id("find"))),
            "search completion must not move focus"
        );

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        assert!(ctx.memory(|memory| memory.has_focus(results_list_id())));
        assert!(app.selection.is_some());
    }

    #[cfg(windows)]
    #[test]
    fn error_state_outranks_a_stale_no_match_summary() {
        let dir = tempfile::tempdir().unwrap();
        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        app.browse_mode = false;
        app.rows.clear();
        app.active = None;
        app.last_summary = Some(SearchSummary {
            files_scanned: 1,
            files_matched: 0,
            hits: 0,
            errors: 0,
            elapsed: Duration::ZERO,
            cancelled: false,
        });
        app.last_query = Some(QueryDesc {
            pattern: "old query".to_string(),
            mode: MatchMode::Literal,
            case_mode: CaseMode::Smart,
            whole_word: false,
        });
        app.error = Some("Invalid search pattern: unclosed group".to_string());

        let state = app.empty_state_data().expect("error state should render");
        assert_eq!(state.title, "Search could not start");
        assert!(state
            .hints
            .iter()
            .any(|(_, action)| *action == "Edit pattern"));
    }

    #[cfg(windows)]
    #[test]
    fn enter_on_a_result_opens_the_selected_hit() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "needle\n").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        app.pattern = "needle".to_string();
        app.start_search();
        wait_for_test_search(&ctx, &mut app, &mut frame);
        assert!(!app.rows.is_empty());
        app.editor = Some(
            ResolvedEditor::from_template(r"C:\definitely-missing\missing-editor.exe").unwrap(),
        );

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        assert!(ctx.memory(|memory| memory.has_focus(results_list_id())));
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Enter, egui::Modifiers::NONE)],
        );
        assert!(
            app.error
                .as_deref()
                .is_some_and(|message| message.contains("Could not start")),
            "Enter should open the selected result: {:?}",
            app.error
        );
    }

    #[cfg(windows)]
    #[test]
    fn focus_shortcuts_cycle_panes_and_sort_browse() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "a").unwrap();
        fs::write(dir.path().join("beta.txt"), "b").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        let command = command_modifiers();
        let command_shift = command_shift_modifiers();

        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::L, command)],
            command,
        );
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("root"))));

        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F, command)],
            command,
        );
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("find"))));

        for expected in [FocusRegion::In, FocusRegion::List, FocusRegion::FileName] {
            pump_test_frame_with_modifiers(
                &ctx,
                &mut app,
                &mut frame,
                vec![test_key(Key::Tab, command)],
                command,
            );
            let focused = ctx.memory(|memory| memory.focused());
            match expected {
                FocusRegion::FileName => {
                    assert!(ctx
                        .memory(|memory| { memory.has_focus(widgets::text_field_id("file_name")) }))
                }
                FocusRegion::Find => assert!(
                    ctx.memory(|memory| { memory.has_focus(widgets::text_field_id("find")) })
                ),
                FocusRegion::In => assert!(
                    ctx.memory(|memory| { memory.has_focus(widgets::text_field_id("root")) })
                ),
                FocusRegion::List => assert_eq!(focused, Some(browse_list_id())),
                _ => unreachable!(),
            }
        }

        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F, command_shift)],
            command_shift,
        );
        assert!(app.filters_open);
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("include"))));

        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Tab, command)],
            command,
        );
        assert!(ctx.memory(|memory| memory.has_focus(browse_list_id())));

        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Tab, command_shift)],
            command_shift,
        );
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("include"))));

        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F, command_shift)],
            command_shift,
        );
        assert!(!app.filters_open);
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("find"))));

        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Num1, command)],
            command,
        );
        assert_eq!(app.source.sort.column, BrowseColumn::Name);
        assert!(!app.source.sort.descending);

        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Num1, command)],
            command,
        );
        assert!(app.source.sort.descending);
    }

    #[cfg(windows)]
    #[test]
    fn ctrl_f_selects_the_existing_query() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "a").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        app.pattern = "needle".to_string();
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());

        let command = command_modifiers();
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F, command)],
            command,
        );
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("find"))));
        let state = eframe::egui::widgets::text_edit::TextEditState::load(
            &ctx,
            widgets::text_field_id("find"),
        )
        .expect("Find should have persisted edit state");
        let range = state
            .cursor
            .char_range()
            .expect("Find should have a selection");
        assert_eq!(range.primary.index, 6);
        assert_eq!(range.secondary.index, 0);
    }

    #[cfg(windows)]
    #[test]
    fn preferences_and_shortcuts_capture_escape_and_restore_focus() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "a").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        let command = command_modifiers();

        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Comma, command)],
            command,
        );
        assert!(app.preferences_open);
        assert!(
            !ctx.memory(|memory| memory.has_focus(widgets::text_field_id("file_name"))),
            "Preferences should take focus away from File name"
        );

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F1, egui::Modifiers::NONE)],
        );
        assert!(app.shortcuts_open);
        assert!(app.preferences_open);
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Escape, egui::Modifiers::NONE)],
        );
        assert!(!app.shortcuts_open);
        assert!(app.preferences_open);

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Escape, egui::Modifiers::NONE)],
        );
        assert!(!app.preferences_open);
        // A closing modal layer blocks background focus for one frame; the
        // pending restore lands on the frame after that.
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("file_name"))));

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F1, egui::Modifiers::NONE)],
        );
        assert!(app.shortcuts_open);
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Escape, egui::Modifiers::NONE)],
        );
        assert!(!app.shortcuts_open);
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("file_name"))));
    }

    #[cfg(windows)]
    #[test]
    fn shortcuts_overlay_fits_the_minimum_window_size() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "a").unwrap();
        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        app.shortcuts_open = true;

        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(780.0, 480.0));
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                eframe::App::update(&mut app, ctx, &mut frame);
            });
        }
        let rect = ctx
            .memory(|memory| memory.area_rect(Id::new("shortcuts_modal")))
            .expect("shortcuts overlay should have an area");
        assert!(
            rect.top() >= screen.top() && rect.bottom() <= screen.bottom(),
            "shortcuts overlay height must fit 780x480: {rect:?} outside {screen:?}"
        );
        assert!(
            rect.left() >= screen.left() && rect.right() <= screen.right(),
            "shortcuts overlay width must fit 780x480: {rect:?} outside {screen:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn browse_click_selects_and_enter_enters_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("beta");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("inside.txt"), "inside").unwrap();
        fs::write(dir.path().join("readme.md"), "root").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        assert!(app.browse_mode);
        let first = app.source.entries[0].clone();
        assert!(first.is_dir, "folders must sort above files");
        assert_eq!(first.name, "beta");

        // Click the first named row, which sits below the fixed controls and
        // column header in the 1100x720 layout.
        let click_pos = Pos2::new(80.0, 282.0);
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![
                egui::Event::PointerMoved(click_pos),
                egui::Event::PointerButton {
                    pos: click_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: click_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(app.source.selection, Some(first.path.clone()));

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![egui::Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(app.source.root, Some(folder.clone()));
        assert!(app.root.ends_with("beta"));

        let mut navigated = false;
        for _ in 0..200 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
            if app.source.loaded && app.source.pending.is_none() {
                navigated = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(navigated, "folder listing did not load");
        let names: Vec<&str> = app
            .source
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["inside.txt"]);
        assert!(app.source.history_index == 1);
        app.browse_go_back();
        assert_eq!(app.source.root, Some(dir.path().to_path_buf()));
    }

    #[cfg(windows)]
    #[test]
    fn browse_returns_after_find_is_cleared_and_cancels_the_search() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "needle\n").unwrap();
        fs::write(dir.path().join("beta.txt"), "nothing\n").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        assert!(app.browse_mode);

        // File name is focused at startup; move to Find before typing the
        // content query this test clears.
        let command = command_modifiers();
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F, command)],
            command,
        );
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![egui::Event::Text("needle".to_string())],
        );
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![egui::Event::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(!app.browse_mode);
        assert!(app.active.is_some() || app.last_summary.is_some());

        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        for _ in 0..400 {
            if app.active.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        }
        assert!(app.active.is_none());
        assert!(app
            .last_summary
            .as_ref()
            .is_some_and(|summary| summary.files_matched == 1));

        // A search submit surrenders the field's focus; click back into Find
        // before clearing the query, as a user would.
        let find_pos = Pos2::new(300.0, 88.0);
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![
                egui::Event::PointerMoved(find_pos),
                egui::Event::PointerButton {
                    pos: find_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: find_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        for _ in 0.."needle".len() {
            pump_test_frame(
                &ctx,
                &mut app,
                &mut frame,
                vec![egui::Event::Key {
                    key: Key::Backspace,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        assert_eq!(app.pattern, "");
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(app.browse_mode);
        assert!(app.active.is_none());

        let mut loaded = false;
        for _ in 0..400 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
            if app.source.loaded && app.source.pending.is_none() {
                loaded = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(loaded, "browse listing did not reload");
        assert_eq!(app.source.root, Some(dir.path().to_path_buf()));
    }

    #[cfg(windows)]
    #[test]
    fn invalid_in_path_keeps_the_last_browse_listing() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("beta");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("inside.txt"), "inside").unwrap();
        fs::write(dir.path().join("root.txt"), "root").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        let root_before = app.source.root.clone();
        let entries_before = app.source.entries.clone();

        app.root = dir.path().join("missing").display().to_string();
        app.commit_browse_root();
        assert!(app.source.error.is_some());
        assert_eq!(app.source.root, root_before);
        assert_eq!(app.source.entries.len(), entries_before.len());

        app.root = folder.display().to_string();
        app.commit_browse_root();
        assert!(app.source.error.is_none());
        assert_eq!(app.source.root, Some(folder));
    }

    #[cfg(windows)]
    #[test]
    fn browse_header_click_changes_the_sort() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("file2.txt"), "2").unwrap();
        fs::write(dir.path().join("file10.txt"), "10").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        assert_eq!(app.source.sort.column, BrowseColumn::Modified);
        assert!(app.source.sort.descending);

        let header_pos = Pos2::new(30.0, 255.0);
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![
                egui::Event::PointerMoved(header_pos),
                egui::Event::PointerButton {
                    pos: header_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: header_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert_eq!(app.source.sort.column, BrowseColumn::Name);
        assert!(!app.source.sort.descending);
        let names: Vec<&str> = app
            .source
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["file2.txt", "file10.txt"]);
    }

    #[cfg(windows)]
    #[test]
    fn tab_in_empty_file_name_moves_focus_to_find() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "a").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        app.history.record(HistoryField::FileName, "*.rs");
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("file_name"))));

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Tab, egui::Modifiers::NONE)],
        );
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert_eq!(app.file_name, "", "Tab must not accept a suggestion");
        assert!(
            ctx.memory(|memory| memory.has_focus(widgets::text_field_id("find"))),
            "Tab in an empty File name field should focus Find"
        );
    }

    #[cfg(windows)]
    #[test]
    fn file_name_default_focus_filters_browse_without_opening_filters() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.rs"), "a").unwrap();
        fs::write(dir.path().join("beta.txt"), "b").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        assert!(!app.filters_open);
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("file_name"))));

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![egui::Event::Text("*.rs".to_string())],
        );
        assert_eq!(app.file_name, "*.rs");
        assert!(!app.filters_open);
        std::thread::sleep(Duration::from_millis(BROWSE_FILTER_DEBOUNCE_MS + 60));
        for _ in 0..400 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
            if app.source.pending.is_none() && app.source.pending_filter.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let names: Vec<&str> = app
            .source
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["alpha.rs"]);
    }

    #[cfg(windows)]
    #[test]
    fn browse_filters_debounce_and_clear_restores_the_list() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.rs"), "a").unwrap();
        fs::write(dir.path().join("beta.txt"), "b").unwrap();
        fs::create_dir_all(dir.path().join("docs")).unwrap();
        fs::write(dir.path().join("docs").join("guide.md"), "d").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        assert_eq!(app.source.entries.len(), 3);

        app.file_name = "*.rs".to_string();
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(app.source.pending_filter.is_some());
        std::thread::sleep(Duration::from_millis(BROWSE_FILTER_DEBOUNCE_MS + 60));
        for _ in 0..400 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
            if app.source.pending.is_none() && app.source.pending_filter.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let names: Vec<&str> = app
            .source
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["alpha.rs"]);

        app.clear_browse_filters();
        for _ in 0..400 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
            if app.source.pending.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.source.entries.len(), 3);
        assert_eq!(app.file_name, "");
    }

    #[cfg(windows)]
    #[test]
    fn browse_navigation_resets_file_name_filter() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "a").unwrap();
        let folder = dir.path().join("sub");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("inside.txt"), "inside").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);

        app.file_name = "sub".to_string();
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        std::thread::sleep(Duration::from_millis(BROWSE_FILTER_DEBOUNCE_MS + 60));
        for _ in 0..400 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
            if app.source.pending.is_none() && app.source.pending_filter.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let names: Vec<&str> = app
            .source
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["sub"]);

        app.refresh_browse_now();
        for _ in 0..400 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
            if app.source.pending.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            app.file_name, "sub",
            "refreshing the same folder must keep the File name filter"
        );

        app.activate_browse_path(&folder, true, false);
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        assert_eq!(
            app.file_name, "",
            "entering a new folder must clear the File name filter"
        );
        assert_eq!(app.source.root, Some(folder));
        let names: Vec<&str> = app
            .source
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, vec!["inside.txt"]);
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

    #[cfg(windows)]
    #[test]
    fn ctrl_right_opens_destination_without_entering_the_source_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("beta");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("inside.txt"), "inside").unwrap();
        fs::write(dir.path().join("root.txt"), "root").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        assert_eq!(app.source.selection, Some(folder.clone()));
        let root_before = app.source.root.clone();
        let command = command_modifiers();

        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, command)],
            command,
        );
        assert!(app.destination_open);
        assert_eq!(
            app.source.root, root_before,
            "Ctrl+Right must not enter the selected Source folder"
        );
        assert_eq!(app.destination.root, root_before);
        assert_eq!(app.active_pane, PaneId::Destination);
        assert_eq!(
            ctx.memory(|memory| memory.focused()),
            Some(destination_list_id()),
            "Ctrl+Right must focus the Destination list immediately"
        );

        // Release Ctrl+Right so the later plain Right is not treated as a
        // repeat of the still-held key.
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key_release(Key::ArrowRight, command)],
        );
        for _ in 0..40 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        }
        assert!(
            app.destination_anim > 0.999,
            "fold-out animation should finish"
        );

        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowLeft, command)],
            command,
        );
        assert!(!app.destination_open);
        assert_eq!(app.active_pane, PaneId::Source);
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(ctx.memory(|memory| memory.has_focus(browse_list_id())));

        // Right alone still enters the selected folder in the Source.
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, egui::Modifiers::NONE)],
        );
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        assert_eq!(app.source.root, Some(folder));
    }

    #[cfg(windows)]
    #[test]
    fn destination_keeps_folder_sort_selection_and_history_across_hide_show() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("beta");
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join("inside.txt");
        fs::write(&file, "inside").unwrap();
        fs::write(dir.path().join("root.txt"), "root").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        let command = command_modifiers();
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, command)],
            command,
        );
        wait_for_test_destination(&ctx, &mut app, &mut frame);
        let source_generation = app.source.generation;
        let destination_generation = app.destination.generation;
        for _ in 0..30 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        }
        assert_eq!(
            app.source.generation, source_generation,
            "animation frames must not re-list the Source"
        );
        assert_eq!(
            app.destination.generation, destination_generation,
            "animation frames must not re-list the Destination"
        );
        app.route_pane_to(
            PaneId::Destination,
            folder.clone(),
            BrowseHistoryAction::Push,
            true,
        );
        wait_for_test_destination(&ctx, &mut app, &mut frame);
        app.destination.sort = BrowseSort {
            column: BrowseColumn::Name,
            descending: false,
        };
        app.destination.sort_entries();
        app.destination.selection = Some(file.clone());
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());

        let source_root = app.source.root.clone();
        let source_sort = app.source.sort;
        let source_history = app.source.history.clone();

        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowLeft, command)],
            command,
        );
        assert!(!app.destination_open);
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, command)],
            command,
        );
        wait_for_test_destination(&ctx, &mut app, &mut frame);

        assert_eq!(app.destination.root, Some(folder.clone()));
        assert_eq!(app.destination.sort.column, BrowseColumn::Name);
        assert!(!app.destination.sort.descending);
        assert_eq!(app.destination.selection, Some(file));
        assert!(
            app.destination.history.len() >= 2,
            "Destination history must survive hiding the pane"
        );
        assert_eq!(app.source.root, source_root);
        assert_eq!(app.source.sort, source_sort);
        assert_eq!(app.source.history, source_history);
    }

    #[cfg(windows)]
    #[test]
    fn tab_switches_panes_only_from_file_lists() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("alpha.txt"), "a").unwrap();
        fs::write(dir.path().join("beta.txt"), "b").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        let command = command_modifiers();
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, command)],
            command,
        );
        wait_for_test_destination(&ctx, &mut app, &mut frame);

        // Focus the Source browse list via In + Down.
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::L, command)],
            command,
        );
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert_eq!(
            ctx.memory(|memory| memory.focused()),
            Some(browse_list_id())
        );

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Tab, egui::Modifiers::NONE)],
        );
        assert_eq!(app.active_pane, PaneId::Destination);
        assert_eq!(
            ctx.memory(|memory| memory.focused()),
            Some(destination_list_id())
        );

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Tab, egui::Modifiers::NONE)],
        );
        assert_eq!(app.active_pane, PaneId::Source);
        assert_eq!(
            ctx.memory(|memory| memory.focused()),
            Some(browse_list_id())
        );

        // A text field keeps its normal Tab behavior and does not switch panes.
        let command_shift = command_shift_modifiers();
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::L, command_shift)],
            command_shift,
        );
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("dest_path"))));
        assert_eq!(app.active_pane, PaneId::Destination);
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Tab, egui::Modifiers::NONE)],
        );
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert_eq!(
            app.active_pane,
            PaneId::Destination,
            "Tab in the Destination path field must not switch panes"
        );
        assert!(app.destination_open);
    }

    #[cfg(windows)]
    #[test]
    fn f5_f6_and_ctrl_r_use_the_source_selection_and_destination_folder() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("alpha.txt");
        fs::write(&file, "a").unwrap();
        let destination = dir.path().join("dest");
        fs::create_dir(&destination).unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        let command = command_modifiers();
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, command)],
            command,
        );
        wait_for_test_destination(&ctx, &mut app, &mut frame);
        app.route_pane_to(
            PaneId::Destination,
            destination.clone(),
            BrowseHistoryAction::Reset,
            true,
        );
        wait_for_test_destination(&ctx, &mut app, &mut frame);
        app.source.selection = Some(file.clone());
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());

        // F5 opens the Copy dialog for the Source selection and Destination.
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F5, egui::Modifiers::NONE)],
        );
        let dialog = app
            .file_op_dialog
            .as_ref()
            .expect("F5 should open the copy dialog");
        assert_eq!(dialog.kind, FileOpKind::Copy);
        assert_eq!(dialog.sources, vec![file.clone()]);
        assert_eq!(dialog.destination, destination);
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Escape, egui::Modifiers::NONE)],
        );
        assert!(app.file_op_dialog.is_none());

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F6, egui::Modifiers::NONE)],
        );
        assert_eq!(
            app.file_op_dialog.as_ref().map(|dialog| dialog.kind),
            Some(FileOpKind::Move)
        );
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Escape, egui::Modifiers::NONE)],
        );
        assert!(app.file_op_dialog.is_none());

        // Ctrl+R refreshes the active Destination pane.
        let destination_generation = app.destination.generation;
        let source_generation = app.source.generation;
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::R, command)],
            command,
        );
        assert_eq!(app.destination.generation, destination_generation + 1);
        assert_eq!(app.source.generation, source_generation);

        // Focus the Source list and refresh Source instead.
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::L, command)],
            command,
        );
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowDown, egui::Modifiers::NONE)],
        );
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        let source_generation = app.source.generation;
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::R, command)],
            command,
        );
        assert_eq!(app.source.generation, source_generation + 1);

        // F5 with no source selection shows a message-bar hint.
        app.source.selection = None;
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F5, egui::Modifiers::NONE)],
        );
        assert!(app.file_op_dialog.is_none());
        assert!(app
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("Select a Source item")));

        // F5 with the Destination closed shows a message-bar hint.
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowLeft, command)],
            command,
        );
        assert!(!app.destination_open);
        app.source.selection = Some(file);
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F5, egui::Modifiers::NONE)],
        );
        assert!(app.file_op_dialog.is_none());
        assert!(app
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("Open the Destination pane")));
    }

    #[cfg(windows)]
    #[test]
    fn f5_copy_confirmation_runs_in_background_and_refreshes_the_destination() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("alpha.txt");
        fs::write(&file, "payload").unwrap();
        let destination = dir.path().join("dest");
        fs::create_dir(&destination).unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        let command = command_modifiers();
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, command)],
            command,
        );
        wait_for_test_destination(&ctx, &mut app, &mut frame);
        app.route_pane_to(
            PaneId::Destination,
            destination.clone(),
            BrowseHistoryAction::Reset,
            true,
        );
        wait_for_test_destination(&ctx, &mut app, &mut frame);
        app.source.selection = Some(file.clone());
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F5, egui::Modifiers::NONE)],
        );
        // The dialog is rendered once so its default button gets focus.
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Enter, egui::Modifiers::NONE)],
        );

        let mut finished = false;
        for _ in 0..800 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
            if app.planning_file_op.is_none()
                && app.file_op_running.is_none()
                && app
                    .notice
                    .as_deref()
                    .is_some_and(|notice| notice.contains("Copy complete"))
            {
                finished = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(finished, "copy should finish");
        wait_for_test_destination(&ctx, &mut app, &mut frame);
        assert!(destination.join("alpha.txt").exists());
        assert!(file.exists(), "copy must keep the source");
        assert_eq!(
            app.destination.selection,
            Some(destination.join("alpha.txt"))
        );
        assert!(app
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("Copy complete")));
    }

    #[cfg(windows)]
    #[test]
    fn destination_path_validates_commits_and_escape_returns_to_source() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("inside.txt"), "inside").unwrap();
        fs::write(dir.path().join("root.txt"), "root").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        let command = command_modifiers();
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, command)],
            command,
        );
        wait_for_test_destination(&ctx, &mut app, &mut frame);

        let command_shift = command_shift_modifiers();
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::L, command_shift)],
            command_shift,
        );
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("dest_path"))));
        assert_eq!(app.active_pane, PaneId::Destination);

        // Esc in the Destination path returns focus to the Source and never
        // collapses the panel.
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Escape, egui::Modifiers::NONE)],
        );
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(app.destination_open);
        assert_eq!(app.active_pane, PaneId::Source);
        assert!(ctx.memory(|memory| memory.has_focus(browse_list_id())));

        // Esc in the Destination list returns to the Destination path field.
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, command)],
            command,
        );
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert_eq!(
            ctx.memory(|memory| memory.focused()),
            Some(destination_list_id())
        );
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Escape, egui::Modifiers::NONE)],
        );
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        assert!(ctx.memory(|memory| memory.has_focus(widgets::text_field_id("dest_path"))));
        assert!(app.destination_open);

        let root_before = app.destination.root.clone();
        app.destination.path_input = dir.path().join("missing").display().to_string();
        app.commit_destination_path();
        assert!(app.destination.path_error.is_some());
        assert_eq!(app.destination.root, root_before);
        assert!(app
            .active_callouts()
            .iter()
            .any(|(_, text)| text.contains("Destination folder")));

        app.destination.path_input = sub.display().to_string();
        app.commit_destination_path();
        wait_for_test_destination(&ctx, &mut app, &mut frame);
        assert!(app.destination.path_error.is_none());
        assert_eq!(app.destination.root, Some(sub));
    }

    #[cfg(windows)]
    #[test]
    fn source_search_results_stay_visible_while_destination_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let hit = dir.path().join("alpha.txt");
        fs::write(&hit, "needle here\n").unwrap();
        let destination = dir.path().join("dest");
        fs::create_dir(&destination).unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        app.pattern = "needle".to_string();
        app.start_search();
        wait_for_test_search(&ctx, &mut app, &mut frame);
        assert!(!app.browse_mode);
        assert!(!app.rows.is_empty());

        let command = command_modifiers();
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, command)],
            command,
        );
        wait_for_test_destination(&ctx, &mut app, &mut frame);
        assert!(app.destination_open);
        assert!(!app.browse_mode, "Source must stay in search-results mode");
        assert!(
            !app.rows.is_empty(),
            "Source search results must stay rendered"
        );
        assert!(!app.destination.entries.is_empty());
        app.route_pane_to(
            PaneId::Destination,
            destination.clone(),
            BrowseHistoryAction::Reset,
            true,
        );
        wait_for_test_destination(&ctx, &mut app, &mut frame);

        app.selection = Some(Selection::Header(0));
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F5, egui::Modifiers::NONE)],
        );
        let dialog = app
            .file_op_dialog
            .as_ref()
            .expect("F5 should use the selected search result");
        assert_eq!(dialog.sources, vec![hit]);
        assert_eq!(dialog.destination, destination);
    }

    #[cfg(windows)]
    #[test]
    fn f5_conflict_dialog_defaults_to_skip() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("alpha.txt");
        fs::write(&file, "new").unwrap();
        let destination = dir.path().join("dest");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("alpha.txt"), "old").unwrap();

        let (ctx, mut frame, mut app) = test_browse_app(dir.path());
        wait_for_test_browse(&ctx, &mut app, &mut frame);
        let command = command_modifiers();
        pump_test_frame_with_modifiers(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::ArrowRight, command)],
            command,
        );
        wait_for_test_destination(&ctx, &mut app, &mut frame);
        app.route_pane_to(
            PaneId::Destination,
            destination.clone(),
            BrowseHistoryAction::Reset,
            true,
        );
        wait_for_test_destination(&ctx, &mut app, &mut frame);
        app.source.selection = Some(file.clone());
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());

        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::F5, egui::Modifiers::NONE)],
        );
        pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Enter, egui::Modifiers::NONE)],
        );
        for _ in 0..400 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
            if app.conflict_dialog.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            app.conflict_dialog.is_some(),
            "existing target should conflict"
        );
        pump_test_frame(
            &ctx,
            &mut app,
            &mut frame,
            vec![test_key(Key::Enter, egui::Modifiers::NONE)],
        );

        let mut finished = false;
        for _ in 0..800 {
            pump_test_frame(&ctx, &mut app, &mut frame, Vec::new());
            if app.file_op_running.is_none()
                && app
                    .notice
                    .as_deref()
                    .is_some_and(|notice| notice.contains("Copy complete"))
            {
                finished = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(finished);
        wait_for_test_destination(&ctx, &mut app, &mut frame);
        assert_eq!(
            fs::read_to_string(destination.join("alpha.txt")).unwrap(),
            "old",
            "the safe default must keep the existing destination file"
        );
        assert!(file.exists());
        assert!(
            app.notice.as_deref().is_some_and(
                |notice| notice.contains("Copy complete") && notice.contains("skipped 1")
            )
        );
    }
}

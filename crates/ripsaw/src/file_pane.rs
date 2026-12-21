//! Shared state and rendering for one Browse file pane.
//!
//! Both the Source pane and the fold-out Destination pane use this component.
//! The app owns two independent `FilePane` values; each has its own folder,
//! listing, sort, selection, history, generation token, and pending request.
//! The module is egui-aware only in its render methods; navigation, history,
//! listing and sorting logic can be tested without a window.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Color32, Context, CornerRadius, CursorIcon, EventFilter, Galley, Id, Key, Painter, Pos2,
    Rect, ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2, WidgetInfo, WidgetType,
};
use rg_search_core::{BrowseEntry, BrowseListing, BrowseOptions, BrowsePlan, CaseMode};

use crate::settings::strip_verbatim_prefix;
use crate::theme::{
    Palette, TypeTone, CONTROL_HEIGHT, FONT_BUTTON, FONT_SMALL, FONT_SUMMARY, FONT_TITLE, FONT_UI,
    HAIRLINE_WIDTH, RADIUS_CHIP, RADIUS_CONTROL, RADIUS_ROW, SPACE_1, SPACE_2, SPACE_3, SPACE_4,
    SUMMARY_HEIGHT,
};
use crate::wake::Wakeup;
use crate::widgets::{self, ButtonRole, FieldCompletionState};

pub const BROWSE_FILTER_DEBOUNCE_MS: u64 = 180;
pub const BROWSE_ROW_HEIGHT: f32 = 30.0;
const BROWSE_HEADER_HEIGHT: f32 = 28.0;
const BROWSE_MODIFIED_WIDTH: f32 = 170.0;
const BROWSE_SIZE_WIDTH: f32 = 96.0;
const BROWSE_TYPE_WIDTH: f32 = 116.0;
const BROWSE_TYPE_CHIP_WIDTH: f32 = 92.0;
const BROWSE_TYPE_CHIP_HEIGHT: f32 = 20.0;
const BROWSE_ICON_SIZE: f32 = 22.0;
const BROWSE_ICON_GAP: f32 = SPACE_2;
const BROWSE_STAT_HEIGHT: f32 = 22.0;
const BROWSE_STAT_PAD_X: f32 = 10.0;
const BROWSE_STAT_DOT: f32 = 5.0;
const BROWSE_STAT_DOT_GAP: f32 = 6.0;
const BROWSE_CELL_PAD: f32 = 10.0;
const BROWSE_UP_WIDTH: f32 = 44.0;
const BROWSE_REFRESH_WIDTH: f32 = 66.0;
const BROWSE_ACTION_GAP: f32 = SPACE_2;
/// Width of the discovery chevron in a pane strip.
const BROWSE_CHEVRON_WIDTH: f32 = 24.0;
/// Seconds the pointer may rest on a Browse row before its path tooltip is
/// dismissed. Moving the pointer starts a fresh window.
pub const BROWSE_TOOLTIP_IDLE_HIDE: f32 = 3.0;
/// Typed-prefix selection in the Destination resets after this pause.
const TYPE_SEARCH_TIMEOUT: Duration = Duration::from_millis(1000);

/// Pane identity. It is part of every widget ID so the two panes never share
/// focus, scroll position, or text-edit state.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum PaneId {
    Source,
    Destination,
}

impl PaneId {
    pub fn label(self) -> &'static str {
        match self {
            PaneId::Source => "Source",
            PaneId::Destination => "Destination",
        }
    }

    pub fn list_focus_id(self) -> Id {
        match self {
            PaneId::Source => Id::new("ripsaw_browse_list"),
            PaneId::Destination => Id::new("ripsaw_destination_list"),
        }
    }

    pub fn scroll_id(self) -> &'static str {
        match self {
            PaneId::Source => "browse_table",
            PaneId::Destination => "destination_browse_table",
        }
    }

    pub fn path_field_id(self) -> Id {
        match self {
            PaneId::Source => widgets::text_field_id("root"),
            PaneId::Destination => widgets::text_field_id("dest_path"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BrowseColumn {
    Name,
    Type,
    Modified,
    Size,
}

impl BrowseColumn {
    pub fn label(self) -> &'static str {
        match self {
            BrowseColumn::Name => "Name",
            BrowseColumn::Type => "Type",
            BrowseColumn::Modified => "Modified",
            BrowseColumn::Size => "Size",
        }
    }
}

/// Which optional columns fit in a pane at its current width. The Type column
/// is hidden first, then Modified; Name and Size always remain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColumnVisibility {
    pub show_type: bool,
    pub show_modified: bool,
}

pub fn column_visibility(width: f32) -> ColumnVisibility {
    ColumnVisibility {
        show_type: width >= 540.0,
        show_modified: width >= 380.0,
    }
}

/// Broad content groups used for the Browse table's colour accents and Type
/// column. The variants are ordered to match the Type column's ascending sort.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum FileCategory {
    Folder,
    Code,
    Document,
    Image,
    Media,
    Archive,
    Data,
    Executable,
    Other,
}

impl FileCategory {
    pub fn label(self) -> &'static str {
        match self {
            FileCategory::Folder => "Folder",
            FileCategory::Code => "Code",
            FileCategory::Document => "Document",
            FileCategory::Image => "Image",
            FileCategory::Media => "Media",
            FileCategory::Archive => "Archive",
            FileCategory::Data => "Data",
            FileCategory::Executable => "Executable",
            FileCategory::Other => "Other",
        }
    }

    pub fn kind_label(self) -> &'static str {
        match self {
            FileCategory::Folder => "folder",
            FileCategory::Code => "code file",
            FileCategory::Document => "document file",
            FileCategory::Image => "image file",
            FileCategory::Media => "media file",
            FileCategory::Archive => "archive file",
            FileCategory::Data => "data file",
            FileCategory::Executable => "executable file",
            FileCategory::Other => "other file",
        }
    }

    pub fn tone(self, palette: &Palette) -> TypeTone {
        let colors = &palette.file_types;
        match self {
            FileCategory::Folder => colors.folder,
            FileCategory::Code => colors.code,
            FileCategory::Document => colors.document,
            FileCategory::Image => colors.image,
            FileCategory::Media => colors.media,
            FileCategory::Archive => colors.archive,
            FileCategory::Data => colors.data,
            FileCategory::Executable => colors.executable,
            FileCategory::Other => colors.other,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BrowseSort {
    pub column: BrowseColumn,
    pub descending: bool,
}

impl Default for BrowseSort {
    fn default() -> Self {
        Self {
            column: BrowseColumn::Modified,
            descending: true,
        }
    }
}

impl BrowseSort {
    pub fn header_clicked(&mut self, column: BrowseColumn) {
        if self.column == column {
            self.descending = !self.descending;
        } else {
            self.column = column;
            self.descending = matches!(column, BrowseColumn::Modified | BrowseColumn::Size);
        }
    }

    pub fn header_text(&self, column: BrowseColumn) -> String {
        let label = column.label();
        if self.column == column {
            format!("{label} {}", if self.descending { "↓" } else { "↑" })
        } else {
            label.to_string()
        }
    }
}

/// The state of every input that affects a folder listing. Text-like fields
/// are debounced; the other flags are applied immediately.
#[derive(Clone, PartialEq, Eq)]
pub struct BrowseFilterKey {
    pub file_name: String,
    pub fuzzy_file_names: bool,
    pub include_globs: String,
    pub exclude_globs: String,
    pub search_hidden: bool,
    pub respect_gitignore: bool,
    pub exclude_binary: bool,
    pub case_mode: CaseMode,
}

impl BrowseFilterKey {
    pub fn options(&self, root: PathBuf) -> BrowseOptions {
        BrowseOptions {
            root,
            file_name: self.file_name.clone(),
            fuzzy_file_names: self.fuzzy_file_names,
            include_globs: self.include_globs.clone(),
            exclude_globs: self.exclude_globs.clone(),
            search_hidden: self.search_hidden,
            respect_gitignore: self.respect_gitignore,
            exclude_binary: self.exclude_binary,
            case_mode: self.case_mode,
        }
    }

    fn non_text_eq(&self, other: &BrowseFilterKey) -> bool {
        self.fuzzy_file_names == other.fuzzy_file_names
            && self.search_hidden == other.search_hidden
            && self.respect_gitignore == other.respect_gitignore
            && self.exclude_binary == other.exclude_binary
            && self.case_mode == other.case_mode
    }
}

pub struct BrowsePending {
    receiver: Receiver<(u64, BrowseListing)>,
    cancel: Arc<AtomicBool>,
    wake: Wakeup,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BrowseHistoryAction {
    Push,
    Keep,
    Reset,
}

/// A Browse row the user chose to open. Keeping the listing's binary
/// classification here lets activation pick the default Windows action for
/// non-text files and the configured editor for text files.
#[derive(Clone)]
pub struct BrowseActivation {
    pub path: PathBuf,
    pub is_dir: bool,
    pub binary: bool,
}

/// Binary files stay visible in Browse and can be selected, but are dimmed
/// while the Exclude binary files filter keeps them out of search scope.
pub fn browse_entry_dimmed(entry: &BrowseEntry, exclude_binary: bool) -> bool {
    exclude_binary && entry.binary
}

/// Shows the Browse row path tooltip while the pointer is still moving over
/// the row. Resting the pointer dismisses it after [`BROWSE_TOOLTIP_IDLE_HIDE`]
/// seconds, so a stationary cursor cannot leave the popup covering the table;
/// the next pointer movement starts the window over.
pub fn show_browse_row_tooltip(
    ui: &Ui,
    response: egui::Response,
    tooltip: impl Into<egui::WidgetText>,
) -> egui::Response {
    if !response.hovered() {
        return response;
    }
    let idle = ui.input(|input| input.pointer.time_since_last_movement());
    let remaining = BROWSE_TOOLTIP_IDLE_HIDE - idle;
    if remaining.is_nan() || remaining <= 0.0 {
        return response;
    }
    let response = response.on_hover_text(tooltip);
    ui.ctx()
        .request_repaint_after(Duration::from_secs_f32(remaining));
    response
}

#[derive(Default)]
pub struct ListKeyInput {
    pub up: bool,
    pub down: bool,
    pub page_up: bool,
    pub page_down: bool,
    pub home: bool,
    pub end: bool,
    pub enter: bool,
    pub space: bool,
    pub left: bool,
    pub right: bool,
    pub text: String,
}

pub fn list_key_input(ui: &Ui) -> ListKeyInput {
    ui.input(|input| {
        let plain = input.modifiers.is_none();
        let pressed_once = |key: Key| {
            input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        key: event_key,
                        pressed: true,
                        repeat: false,
                        ..
                    } if *event_key == key
                )
            })
        };
        let space_key = input.key_pressed(Key::Space);
        let mut text = String::new();
        for event in &input.events {
            if let egui::Event::Text(value) = event {
                if space_key && value == " " {
                    continue;
                }
                if value.chars().any(char::is_control) {
                    continue;
                }
                text.push_str(value);
            }
        }
        ListKeyInput {
            up: plain && input.key_pressed(Key::ArrowUp),
            down: plain && input.key_pressed(Key::ArrowDown),
            page_up: plain && input.key_pressed(Key::PageUp),
            page_down: plain && input.key_pressed(Key::PageDown),
            home: plain && input.key_pressed(Key::Home),
            end: plain && input.key_pressed(Key::End),
            enter: plain && pressed_once(Key::Enter),
            space: plain && pressed_once(Key::Space),
            left: plain && pressed_once(Key::ArrowLeft),
            right: plain && pressed_once(Key::ArrowRight),
            text,
        }
    })
}

/// Focus placement for a path field that the app asked to focus.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FocusPlacement {
    Keep,
    SelectAll,
    CaretEnd,
}

/// Read-only rendering inputs supplied by the app for one pane frame.
pub struct PaneUi<'a> {
    pub palette: &'a Palette,
    pub exclude_binary: bool,
    pub active: bool,
    pub modal_open: bool,
    pub filter_count: usize,
    pub label: &'a str,
    /// Destination-like panes render an editable path field in their strip and
    /// always keep a focusable list container, even when empty.
    pub path_editable: bool,
    pub path_focus: Option<FocusPlacement>,
    pub show_chevron: bool,
    pub destination_open: bool,
    pub chevron_tooltip: Option<&'a str>,
    pub refresh_tooltip: &'a str,
    pub up_tooltip: &'a str,
}

/// User actions collected while rendering one pane. The app applies them after
/// both panes have painted.
#[derive(Default)]
pub struct PaneActions {
    pub activate: Option<BrowseActivation>,
    pub go_up: bool,
    pub refresh: bool,
    pub clear_filters: bool,
    pub commit_path: bool,
    pub toggle_destination: bool,
    pub focus_path: bool,
    pub focus_list: bool,
    pub path_focus_applied: bool,
    pub typed_filter: Option<String>,
    pub scroll_to: Option<usize>,
}

impl PaneActions {
    fn merge(&mut self, other: PaneActions) {
        if other.activate.is_some() {
            self.activate = other.activate;
        }
        self.go_up |= other.go_up;
        self.refresh |= other.refresh;
        self.clear_filters |= other.clear_filters;
        self.commit_path |= other.commit_path;
        self.toggle_destination |= other.toggle_destination;
        self.focus_path |= other.focus_path;
        self.focus_list |= other.focus_list;
        self.path_focus_applied |= other.path_focus_applied;
        if other.typed_filter.is_some() {
            self.typed_filter = other.typed_filter;
        }
        if other.scroll_to.is_some() {
            self.scroll_to = other.scroll_to;
        }
    }
}

/// All state of one file pane.
pub struct FilePane {
    pub id: PaneId,
    pub root: Option<PathBuf>,
    pub entries: Vec<BrowseEntry>,
    pub sort: BrowseSort,
    pub selection: Option<PathBuf>,
    pub history: Vec<PathBuf>,
    pub history_index: usize,
    pub pending: Option<BrowsePending>,
    pub applied_filters: Option<BrowseFilterKey>,
    pub pending_filter: Option<(BrowseFilterKey, Instant)>,
    pub loaded: bool,
    pub read_errors: u64,
    pub error: Option<String>,
    pub load_error: Option<String>,
    pub scroll_to_top: bool,
    /// Reclaim focus for the table when it becomes available again after a
    /// folder route, but never when focus has deliberately moved elsewhere.
    pub focus_pending: bool,
    /// Select this path once the next listing arrives (used after a file
    /// operation to reveal the copied/moved item).
    pub select_after_refresh: Option<PathBuf>,
    /// Generation token incremented for every listing request. Results carry
    /// the generation they were requested for and stale results are dropped.
    pub generation: u64,
    /// Destination-only editable path state. Source's path lives in the In
    /// field owned by the app.
    pub path_input: String,
    pub path_error: Option<String>,
    pub path_field: FieldCompletionState,
    type_search: String,
    type_search_at: Option<Instant>,
}

impl FilePane {
    pub fn new(id: PaneId) -> Self {
        Self {
            id,
            root: None,
            entries: Vec::new(),
            sort: BrowseSort::default(),
            selection: None,
            history: Vec::new(),
            history_index: 0,
            pending: None,
            applied_filters: None,
            pending_filter: None,
            loaded: false,
            read_errors: 0,
            error: None,
            load_error: None,
            scroll_to_top: false,
            focus_pending: false,
            select_after_refresh: None,
            generation: 0,
            path_input: String::new(),
            path_error: None,
            path_field: FieldCompletionState::default(),
            type_search: String::new(),
            type_search_at: None,
        }
    }

    pub fn list_focus_id(&self) -> Id {
        self.id.list_focus_id()
    }

    pub fn cancel_pending(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.cancel.store(true, AtomicOrdering::Relaxed);
        }
    }

    /// Start a listing request and bump the generation token. The worker sends
    /// its generation with the listing so late results can never replace a
    /// newer request.
    pub fn request_refresh(&mut self, filters: BrowseFilterKey, ctx: &Context) {
        self.cancel_pending();
        self.pending_filter = None;
        self.applied_filters = Some(filters.clone());
        let Some(root) = self.root.clone() else {
            return;
        };
        let plan = match BrowsePlan::new(filters.options(root)) {
            Ok(plan) => plan,
            Err(err) => {
                self.load_error = Some(err.to_string());
                return;
            }
        };
        self.load_error = None;
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let wake = Wakeup::new(ctx);
        let worker_wake = wake.clone();
        let worker_name = match self.id {
            PaneId::Source => "RipSaw-browse-source",
            PaneId::Destination => "RipSaw-browse-destination",
        };
        let spawned = std::thread::Builder::new()
            .name(worker_name.to_string())
            .spawn(move || {
                let listing = plan.list(&worker_cancel);
                if sender.send((generation, listing)).is_ok() {
                    worker_wake.notify();
                }
            });
        match spawned {
            Ok(_) => {
                self.pending = Some(BrowsePending {
                    receiver,
                    cancel,
                    wake,
                });
            }
            Err(err) => {
                self.load_error = Some(format!("Could not start the folder listing worker: {err}"));
            }
        }
    }

    pub fn poll(&mut self) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        let mut result = pending.receiver.try_recv();
        if let Err(TryRecvError::Empty) = &result {
            // Clear the wake flag only after observing an empty queue, then
            // re-check so a listing sent during the clear cannot be missed.
            pending.wake.clear();
            result = pending.receiver.try_recv();
        }
        match result {
            Ok((generation, listing)) => {
                // Stale results from older requests are dropped by generation
                // and leave the current pane untouched.
                self.apply_listing_message(generation, listing);
            }
            Err(TryRecvError::Empty) => {
                self.pending = Some(pending);
            }
            Err(TryRecvError::Disconnected) => self.worker_stopped(),
        }
    }

    /// Apply a listing message only if it belongs to the current generation.
    pub fn apply_listing_message(&mut self, generation: u64, listing: BrowseListing) -> bool {
        if generation != self.generation {
            return false;
        }
        self.apply_listing(listing);
        true
    }

    fn worker_stopped(&mut self) {
        self.loaded = true;
        self.read_errors = 0;
        self.load_error = Some("The folder listing worker stopped unexpectedly.".to_string());
    }

    pub fn apply_listing(&mut self, listing: BrowseListing) {
        let previous_index = self.selection.as_ref().and_then(|selected| {
            self.entries
                .iter()
                .position(|entry| &entry.path == selected)
        });
        self.entries = listing.entries;
        self.read_errors = listing.errors;
        self.loaded = true;
        self.sort_entries();
        if let Some(desired) = self.select_after_refresh.take() {
            if self.entries.iter().any(|entry| entry.path == desired) {
                self.selection = Some(desired);
                self.scroll_to_top = false;
            }
        }
        if let Some(selected) = &self.selection {
            if !self.entries.iter().any(|entry| &entry.path == selected) {
                self.selection = previous_index.and_then(|index| {
                    (!self.entries.is_empty())
                        .then(|| self.entries[index.min(self.entries.len() - 1)].path.clone())
                });
            }
        }
    }

    pub fn sort_entries(&mut self) {
        sort_browse_entries(&mut self.entries, self.sort);
    }

    pub fn push_history(&mut self, path: PathBuf) {
        if self.history.is_empty() {
            self.history.push(path);
            self.history_index = 0;
            return;
        }
        let keep = (self.history_index + 1).min(self.history.len());
        self.history.truncate(keep);
        if self.history.last() != Some(&path) {
            self.history.push(path);
        }
        self.history_index = self.history.len().saturating_sub(1);
    }

    /// Change this pane's folder. Returns true when the folder actually
    /// changed. The caller is responsible for clearing Source's File name
    /// filter, syncing Destination's path text, and requesting a refresh.
    pub fn route_to(&mut self, path: PathBuf, mut action: BrowseHistoryAction) -> bool {
        let changed = self.root.as_deref() != Some(path.as_path());
        self.error = None;
        self.path_error = None;
        if self.root.is_none() && action == BrowseHistoryAction::Keep {
            action = BrowseHistoryAction::Reset;
        }
        if changed {
            match action {
                BrowseHistoryAction::Push => self.push_history(path.clone()),
                BrowseHistoryAction::Keep => {}
                BrowseHistoryAction::Reset => {
                    self.history = vec![path.clone()];
                    self.history_index = 0;
                }
            }
            self.root = Some(path);
            self.entries.clear();
            self.loaded = false;
            self.read_errors = 0;
            self.selection = None;
            self.scroll_to_top = true;
            self.type_search.clear();
        } else if action == BrowseHistoryAction::Reset {
            self.history = vec![path];
            self.history_index = 0;
        }
        changed
    }

    pub fn parent(&self) -> Option<PathBuf> {
        self.root
            .as_ref()
            .and_then(|root| root.parent())
            .map(Path::to_path_buf)
    }

    pub fn history_back(&mut self) -> Option<PathBuf> {
        if self.history_index == 0 || self.history.is_empty() {
            return None;
        }
        let index = self.history_index - 1;
        let path = self.history[index].clone();
        self.history_index = index;
        Some(path)
    }

    pub fn history_forward(&mut self) -> Option<PathBuf> {
        if self.history_index + 1 >= self.history.len() {
            return None;
        }
        let index = self.history_index + 1;
        let path = self.history[index].clone();
        self.history_index = index;
        Some(path)
    }

    pub fn sync_filters(&mut self, ctx: &Context, now: Instant, current: BrowseFilterKey) {
        if self.root.is_none() {
            return;
        }
        if self.applied_filters.as_ref() == Some(&current) {
            self.pending_filter = None;
            return;
        }
        if let Some((pending, due)) = &self.pending_filter {
            if *pending == current {
                if now >= *due {
                    let filter = pending.clone();
                    self.pending_filter = None;
                    self.request_refresh(filter, ctx);
                } else {
                    ctx.request_repaint_after(*due - now);
                }
                return;
            }
        }
        let immediate = match &self.applied_filters {
            Some(applied) => !applied.non_text_eq(&current),
            None => true,
        };
        if immediate {
            self.pending_filter = None;
            self.request_refresh(current, ctx);
        } else {
            let due = now + Duration::from_millis(BROWSE_FILTER_DEBOUNCE_MS);
            self.pending_filter = Some((current, due));
            ctx.request_repaint_after(Duration::from_millis(BROWSE_FILTER_DEBOUNCE_MS));
        }
    }

    /// Apply keyboard commands for a focused pane list. `filter_typing` is true
    /// for Source, where typing feeds the File name filter (the existing
    /// Browse behavior); Destination does typed-prefix selection instead.
    pub fn handle_list_keys(
        &mut self,
        ui: &Ui,
        page_rows: usize,
        list_gained_focus: bool,
        filter_typing: bool,
    ) -> PaneActions {
        let mut action = PaneActions::default();
        if self.entries.is_empty() {
            let keys = list_key_input(ui);
            if keys.up {
                action.focus_path = true;
            }
            return action;
        }
        let mut index = self
            .selection
            .as_ref()
            .and_then(|selected| {
                self.entries
                    .iter()
                    .position(|entry| &entry.path == selected)
            })
            .unwrap_or(0);
        if list_gained_focus || self.selection.is_none() {
            action.scroll_to = Some(index);
        }
        self.selection = Some(self.entries[index].path.clone());

        let keys = list_key_input(ui);
        let page = page_rows.max(1);
        let last = self.entries.len() - 1;
        let mut moved = false;

        if keys.up {
            if index == 0 {
                action.focus_path = true;
                return action;
            }
            index -= 1;
            moved = true;
        } else if keys.down {
            if index < last {
                index += 1;
                moved = true;
            }
        } else if keys.page_up {
            let target = index.saturating_sub(page);
            moved = target != index;
            index = target;
        } else if keys.page_down {
            let target = (index + page).min(last);
            moved = target != index;
            index = target;
        } else if keys.home {
            moved = index != 0;
            index = 0;
        } else if keys.end {
            moved = index != last;
            index = last;
        } else if keys.left {
            action.go_up = true;
            return action;
        } else if keys.right {
            let entry = &self.entries[index];
            if entry.is_dir {
                action.activate = Some(BrowseActivation {
                    path: entry.path.clone(),
                    is_dir: true,
                    binary: entry.binary,
                });
            }
            return action;
        } else if keys.enter {
            let entry = &self.entries[index];
            action.activate = Some(BrowseActivation {
                path: entry.path.clone(),
                is_dir: entry.is_dir,
                binary: entry.binary,
            });
            return action;
        } else if !keys.text.is_empty() {
            if filter_typing {
                action.typed_filter = Some(keys.text);
                return action;
            }
            let now = Instant::now();
            let reset = self
                .type_search_at
                .map_or(true, |at| now.duration_since(at) > TYPE_SEARCH_TIMEOUT);
            if reset {
                self.type_search.clear();
            }
            self.type_search.push_str(&keys.text);
            self.type_search_at = Some(now);
            let needle = self.type_search.to_lowercase();
            let found = (index..self.entries.len())
                .chain(0..index)
                .find(|&candidate| {
                    self.entries[candidate]
                        .name
                        .to_lowercase()
                        .starts_with(&needle)
                });
            if let Some(found) = found {
                moved = found != index;
                index = found;
            }
        }

        if moved {
            self.selection = Some(self.entries[index].path.clone());
            action.scroll_to = Some(index);
        }
        action
    }

    /// Render the strip, empty state, or table for this pane.
    pub fn render(&mut self, ui: &mut Ui, view: &PaneUi<'_>) -> PaneActions {
        let mut actions = PaneActions::default();
        if view.path_editable {
            let path_actions = self.render_path_row(ui, view);
            actions.merge(path_actions);
            ui.add_space(SPACE_1);
            let (_, row_rect) = ui.allocate_space(Vec2::new(ui.available_width(), SUMMARY_HEIGHT));
            let strip = self.render_count_row(ui, row_rect, view, None);
            actions.merge(strip);
        } else {
            let (_, row_rect) = ui.allocate_space(Vec2::new(ui.available_width(), SUMMARY_HEIGHT));
            let strip = self.render_count_row(ui, row_rect, view, Some(view.label));
            actions.merge(strip);
        }
        ui.add_space(SPACE_1);
        if self.entries.is_empty() {
            if view.path_editable {
                let empty = self.render_empty_with_list(ui, view);
                actions.merge(empty);
            } else {
                let empty = self.render_empty_content(ui, view);
                actions.merge(empty);
            }
        } else {
            let table = self.render_table(ui, view);
            actions.merge(table);
        }
        actions
    }

    fn render_path_row(&mut self, ui: &mut Ui, view: &PaneUi<'_>) -> PaneActions {
        let palette = view.palette;
        let (_, row_rect) = ui.allocate_space(Vec2::new(ui.available_width(), SUMMARY_HEIGHT));
        let center_y = row_rect.center().y;
        let label_right = paint_pane_label(
            ui,
            row_rect.left() + SPACE_3,
            center_y,
            view.label,
            view.active,
            palette,
        );
        let field_left = label_right + SPACE_2;
        let field_right = row_rect.right() - SPACE_3;
        let field_rect = Rect::from_min_size(
            Pos2::new(field_left, row_rect.top() + 2.0),
            Vec2::new((field_right - field_left).max(80.0), CONTROL_HEIGHT),
        );
        let mut actions = PaneActions::default();
        let field_id = self.id.path_field_id();
        let response = {
            let field_state = &mut self.path_field;
            let path_input = &mut self.path_input;
            let mut candidate = |_value: &str, _gained: bool| None;
            widgets::text_field(
                ui,
                field_rect,
                field_id,
                path_input,
                "Destination folder",
                palette,
                field_state,
                &mut candidate,
            )
        };
        if let Some(placement) = view.path_focus {
            response.request_focus();
            let chars = self.path_input.chars().count();
            match placement {
                FocusPlacement::Keep => {}
                FocusPlacement::SelectAll => widgets::select_all_text(ui, field_id, chars),
                FocusPlacement::CaretEnd => widgets::caret_to_end(ui, field_id, chars),
            }
            actions.path_focus_applied = true;
        }
        let enter = ui.input(|input| input.key_pressed(Key::Enter));
        if (response.has_focus() || response.lost_focus()) && enter {
            // Keep typing state in the field, matching Enter in In.
            response.request_focus();
            actions.commit_path = true;
        }
        let enter_list = ui.input(|input| {
            input.modifiers.is_none()
                && input.key_pressed(Key::ArrowDown)
                && !input.modifiers.alt
                && !input.modifiers.shift
        });
        if enter_list && response.has_focus() && !self.entries.is_empty() {
            ui.input_mut(|input| {
                input.consume_key(egui::Modifiers::NONE, Key::ArrowDown);
            });
            actions.focus_list = true;
        }
        actions
    }

    fn render_count_row(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        view: &PaneUi<'_>,
        label: Option<&str>,
    ) -> PaneActions {
        let palette = view.palette;
        let center_y = rect.center().y;
        let mut right = rect.right() - SPACE_3;
        let mut actions = PaneActions::default();
        let chevron_rect = if view.show_chevron {
            let chevron_rect = Rect::from_min_size(
                Pos2::new(
                    right - BROWSE_CHEVRON_WIDTH,
                    center_y - CONTROL_HEIGHT * 0.5,
                ),
                Vec2::new(BROWSE_CHEVRON_WIDTH, CONTROL_HEIGHT),
            );
            right = chevron_rect.left() - BROWSE_ACTION_GAP;
            Some(chevron_rect)
        } else {
            None
        };
        let refresh_rect = Rect::from_min_size(
            Pos2::new(
                right - BROWSE_REFRESH_WIDTH,
                center_y - CONTROL_HEIGHT * 0.5,
            ),
            Vec2::new(BROWSE_REFRESH_WIDTH, CONTROL_HEIGHT),
        );
        let up_right = refresh_rect.left() - BROWSE_ACTION_GAP;
        let up_rect = Rect::from_min_size(
            Pos2::new(up_right - BROWSE_UP_WIDTH, refresh_rect.top()),
            Vec2::new(BROWSE_UP_WIDTH, CONTROL_HEIGHT),
        );
        let up_enabled = self.parent().is_some();
        let refresh_response = widgets::action_button(
            ui,
            refresh_rect,
            "Refresh",
            ButtonRole::Secondary,
            true,
            palette,
            Some(view.refresh_tooltip),
        );
        let up_response = widgets::action_button(
            ui,
            up_rect,
            "Up",
            ButtonRole::Secondary,
            up_enabled,
            palette,
            Some(view.up_tooltip),
        );
        actions.refresh = widgets::activated(ui, &refresh_response);
        actions.go_up = widgets::activated(ui, &up_response);

        let mut text_left = rect.left() + SPACE_3;
        if let Some(label) = label {
            let label_right =
                paint_pane_label(ui, text_left, center_y, label, view.active, palette);
            text_left = label_right + SPACE_2;
        }

        let loading = self.pending.is_some();
        if loading {
            let indicator_rect =
                Rect::from_center_size(Pos2::new(text_left + 7.0, center_y), Vec2::splat(14.0));
            widgets::paint_progress_indicator(ui, indicator_rect, palette.accent);
            text_left += 22.0;
        }

        let reading = self.entries.is_empty()
            && !self.loaded
            && self.error.is_none()
            && self.load_error.is_none();
        let max_width = (up_rect.left() - BROWSE_ACTION_GAP - text_left).max(0.0);
        if reading {
            let font = widgets::ui_font(FONT_SUMMARY);
            let galley =
                widgets::truncated_galley(ui, "Reading folder…", &font, palette.muted, max_width);
            ui.painter().galley(
                Pos2::new(text_left, center_y - galley.size().y * 0.5),
                galley,
                palette.muted,
            );
        } else {
            let folders = self.entries.iter().filter(|entry| entry.is_dir).count() as u64;
            let files = self.entries.len() as u64 - folders;
            let font = widgets::ui_font(FONT_SUMMARY);
            let folder_tone = palette.file_types.folder;
            let file_tone = TypeTone {
                fg: palette.accent,
                bg: palette.accent_soft,
            };
            let folder_text = format_browse_group(folders, "folder");
            let file_text = format_browse_group(files, "file");
            let folder_galley =
                ui.fonts(|fonts| fonts.layout_no_wrap(folder_text, font.clone(), folder_tone.fg));
            let file_galley =
                ui.fonts(|fonts| fonts.layout_no_wrap(file_text, font.clone(), file_tone.fg));
            let chip_gap = BROWSE_ACTION_GAP;
            let total_width = browse_stat_chip_width(&folder_galley)
                + chip_gap
                + browse_stat_chip_width(&file_galley);
            if total_width <= max_width {
                let width =
                    paint_browse_stat_chip(ui, text_left, center_y, folder_galley, folder_tone);
                paint_browse_stat_chip(
                    ui,
                    text_left + width + chip_gap,
                    center_y,
                    file_galley,
                    file_tone,
                );
            } else {
                let text = format_browse_counts(folders, files);
                let galley = widgets::truncated_galley(ui, &text, &font, palette.muted, max_width);
                ui.painter().galley(
                    Pos2::new(text_left, center_y - galley.size().y * 0.5),
                    galley,
                    palette.muted,
                );
            }
        }

        if let Some(chevron_rect) = chevron_rect {
            let tooltip = view.chevron_tooltip.unwrap_or(if view.destination_open {
                "Close destination pane (Ctrl+Left)"
            } else {
                "Open destination pane (Ctrl+Right)"
            });
            actions.toggle_destination =
                destination_chevron(ui, chevron_rect, view.destination_open, palette, tooltip);
        }
        actions
    }

    fn render_empty_content(&mut self, ui: &mut Ui, view: &PaneUi<'_>) -> PaneActions {
        let palette = view.palette;
        let mut actions = PaneActions::default();
        if self.loaded && self.focus_pending && !view.modal_open && !view.path_editable {
            actions.focus_path = true;
        }
        if self.error.is_some() || self.load_error.is_some() {
            return actions;
        }
        let reading = !self.loaded;
        let filters_active = view.filter_count > 0;
        let (title, detail, show_clear, spinner) = if reading {
            ("Reading folder…".to_string(), String::new(), false, true)
        } else if self.read_errors > 0 {
            (
                "This folder could not be read".to_string(),
                "Check that it still exists and is accessible, then refresh.".to_string(),
                false,
                false,
            )
        } else if filters_active {
            (
                "No items match the current filters".to_string(),
                "Adjust or clear the active filters to see more of this folder.".to_string(),
                true,
                false,
            )
        } else if view.path_editable {
            (
                "This folder is empty".to_string(),
                "Choose another folder in the Destination path field.".to_string(),
                false,
                false,
            )
        } else {
            (
                "This folder is empty".to_string(),
                "Choose another folder in In, or type a query above.".to_string(),
                false,
                false,
            )
        };

        let available_height = ui.available_height().max(0.0);
        let mut clear_clicked = false;
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), available_height),
            egui::Layout::top_down(egui::Align::Center),
            |ui| {
                ui.add_space((available_height * 0.18).clamp(SPACE_4, 96.0));
                if spinner {
                    widgets::progress_indicator(ui, 18.0, palette.accent);
                    ui.add_space(SPACE_2);
                }
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(&title)
                            .font(widgets::ui_font(FONT_TITLE))
                            .color(palette.text_strong),
                    )
                    .selectable(false),
                );
                if !detail.is_empty() {
                    ui.add_space(SPACE_1);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&detail)
                                .font(widgets::ui_font(FONT_UI))
                                .color(palette.muted),
                        )
                        .selectable(false)
                        .wrap(),
                    );
                }
                if show_clear {
                    ui.add_space(SPACE_3);
                    let response = widgets::sized_button(
                        ui,
                        "Clear filters",
                        ButtonRole::Secondary,
                        true,
                        palette,
                        Some("Reset all file filters"),
                    );
                    if widgets::activated(ui, &response) {
                        clear_clicked = true;
                    }
                }
            },
        );
        actions.clear_filters = clear_clicked;
        actions
    }

    fn render_empty_with_list(&mut self, ui: &mut Ui, view: &PaneUi<'_>) -> PaneActions {
        let list_focus_id = self.list_focus_id();
        if self.focus_pending && !view.modal_open {
            let focused = ui.memory(|memory| memory.focused());
            if focused != Some(list_focus_id) {
                if focused.is_none() {
                    ui.memory_mut(|memory| memory.request_focus(list_focus_id));
                } else {
                    self.focus_pending = false;
                }
            }
        }
        let list_rect = ui.available_rect_before_wrap();
        let response = ui.interact(list_rect, list_focus_id, Sense::click());
        if response.clicked() {
            ui.memory_mut(|memory| memory.request_focus(list_focus_id));
            self.focus_pending = true;
        }
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Other, true, "Destination folder"));
        let list_focused = response.has_focus();
        if list_focused {
            self.focus_pending = true;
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
        let gained_focus = response.gained_focus();
        let mut actions = if list_focused && !view.modal_open {
            self.handle_list_keys(ui, 1, gained_focus, false)
        } else {
            PaneActions::default()
        };
        let empty = self.render_empty_content(ui, view);
        actions.merge(empty);
        actions
    }

    fn render_table(&mut self, ui: &mut Ui, view: &PaneUi<'_>) -> PaneActions {
        let palette = view.palette;
        let grid_width = ui.available_width();
        let columns = column_visibility(grid_width);
        let fixed = BROWSE_SIZE_WIDTH
            + if columns.show_modified {
                BROWSE_MODIFIED_WIDTH
            } else {
                0.0
            }
            + if columns.show_type {
                BROWSE_TYPE_WIDTH
            } else {
                0.0
            };
        let name_width = (grid_width - fixed).max(120.0);
        let header_height = BROWSE_HEADER_HEIGHT;

        let (_, header_rect) = ui.allocate_space(Vec2::new(grid_width, header_height));
        ui.painter().rect_filled(
            header_rect,
            CornerRadius::same(RADIUS_CONTROL),
            palette.panel_bg,
        );
        let center_y = header_rect.center().y;

        let mut header_columns: Vec<(BrowseColumn, Rect, f32)> = Vec::new();
        let mut x = header_rect.left();
        let name_rect = Rect::from_min_max(
            Pos2::new(x, header_rect.top()),
            Pos2::new(x + name_width, header_rect.bottom()),
        );
        header_columns.push((BrowseColumn::Name, name_rect, name_width));
        x += name_width;
        if columns.show_type {
            let rect = Rect::from_min_max(
                Pos2::new(x, header_rect.top()),
                Pos2::new(x + BROWSE_TYPE_WIDTH, header_rect.bottom()),
            );
            header_columns.push((BrowseColumn::Type, rect, BROWSE_TYPE_WIDTH));
            x += BROWSE_TYPE_WIDTH;
        }
        if columns.show_modified {
            let rect = Rect::from_min_max(
                Pos2::new(x, header_rect.top()),
                Pos2::new(x + BROWSE_MODIFIED_WIDTH, header_rect.bottom()),
            );
            header_columns.push((BrowseColumn::Modified, rect, BROWSE_MODIFIED_WIDTH));
            x += BROWSE_MODIFIED_WIDTH;
        }
        let _ = x;
        let size_rect = Rect::from_min_max(
            Pos2::new(header_rect.right() - BROWSE_SIZE_WIDTH, header_rect.top()),
            Pos2::new(header_rect.right(), header_rect.bottom()),
        );
        header_columns.push((BrowseColumn::Size, size_rect, BROWSE_SIZE_WIDTH));

        let mut clicked_column = None;
        for (index, (column, rect, _width)) in header_columns.iter().enumerate() {
            let response = ui
                .interact(
                    *rect,
                    ui.id().with(("browse_header", index)),
                    Sense::click(),
                )
                .on_hover_text(format!("Sort by {}", column.label()));
            if widgets::activated(ui, &response) {
                clicked_column = Some(*column);
                // The sort activation key must not also reach the list that
                // takes focus immediately after sorting.
                ui.input_mut(|input| {
                    input.consume_key(egui::Modifiers::NONE, Key::Enter);
                    input.consume_key(egui::Modifiers::NONE, Key::Space);
                });
            }
            if response.has_focus() {
                widgets::paint_focus_ring(ui, *rect, RADIUS_CONTROL, palette);
            }
            if response.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, column.label()));
        }
        if let Some(column) = clicked_column {
            self.sort.header_clicked(column);
            self.sort_entries();
            self.focus_pending = true;
            ui.memory_mut(|memory| memory.request_focus(self.list_focus_id()));
        }

        let header_font = widgets::ui_font(FONT_SMALL);
        for (column, rect, width) in &header_columns {
            let label = self.sort.header_text(*column);
            let active = self.sort.column == *column;
            let color = if active {
                palette.accent
            } else {
                palette.muted
            };
            let galley = widgets::truncated_galley(
                ui,
                &label,
                &header_font,
                color,
                (width - 2.0 * BROWSE_CELL_PAD).max(0.0),
            );
            let x = match column {
                BrowseColumn::Size => header_rect.right() - BROWSE_CELL_PAD - galley.size().x,
                _ => rect.left() + BROWSE_CELL_PAD,
            };
            if active {
                let pill_rect = Rect::from_center_size(
                    Pos2::new(x + galley.size().x * 0.5, center_y),
                    Vec2::new(galley.size().x + 2.0 * SPACE_2, 20.0),
                );
                ui.painter().rect_filled(
                    pill_rect,
                    CornerRadius::same(RADIUS_CHIP),
                    palette.accent_soft,
                );
            }
            ui.painter().galley(
                Pos2::new(x, center_y - galley.size().y * 0.5),
                galley,
                color,
            );
        }
        ui.painter().hline(
            header_rect.x_range(),
            header_rect.bottom(),
            Stroke::new(HAIRLINE_WIDTH, palette.border),
        );

        let available_height = ui.available_height().max(0.0);
        let list_focus_id = self.list_focus_id();
        let dialogs_open = view.modal_open;

        // A folder route unmounts the table while the new listing loads. Keep
        // keyboard focus pending so the table gets it back when rows arrive;
        // if focus is on another control, respect that instead.
        if self.focus_pending && !dialogs_open {
            let focused = ui.memory(|memory| memory.focused());
            if focused != Some(list_focus_id) {
                if focused.is_none() {
                    ui.memory_mut(|memory| memory.request_focus(list_focus_id));
                } else {
                    self.focus_pending = false;
                }
            }
        }

        let list_rect = ui.available_rect_before_wrap();
        let list_response = ui.interact(list_rect, list_focus_id, Sense::click());
        if list_response.clicked() {
            ui.memory_mut(|memory| memory.request_focus(list_focus_id));
            self.focus_pending = true;
        }
        list_response.widget_info(|| WidgetInfo::labeled(WidgetType::Other, true, "Browse folder"));
        let list_focused = list_response.has_focus();
        if list_focused {
            self.focus_pending = true;
            // Arrow keys belong to the list cursor, and Esc is handled by the
            // app after the ghost-suggestion layer. Claim them so egui's
            // spatial focus navigation cannot walk off the table.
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
        let mut actions = if list_focused && !dialogs_open {
            let page_rows = ((available_height / BROWSE_ROW_HEIGHT).floor() as usize).max(1);
            self.handle_list_keys(ui, page_rows, gained_focus, !view.path_editable)
        } else {
            PaneActions::default()
        };

        let scroll_to = actions.scroll_to;
        let mut activate = actions.activate.take();
        let go_up = actions.go_up;

        let mut scroll = ScrollArea::vertical()
            .id_salt(self.id.scroll_id())
            .auto_shrink([false, false]);
        if self.scroll_to_top {
            scroll = scroll.vertical_scroll_offset(0.0);
            self.scroll_to_top = false;
        }

        let entries = &self.entries;
        let exclude_binary = view.exclude_binary;
        let mut selection = self.selection.clone();
        let mut row_focus_requested = false;
        let name_font = widgets::ui_font(FONT_UI);
        let meta_font = widgets::ui_font(FONT_SMALL);
        let type_left = header_rect.left() + name_width + BROWSE_CELL_PAD;
        let modified_left = if columns.show_type {
            header_rect.left() + name_width + BROWSE_TYPE_WIDTH
        } else {
            header_rect.left() + name_width
        };

        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            scroll.max_height(available_height).show_rows(
                ui,
                BROWSE_ROW_HEIGHT,
                entries.len(),
                |ui, range| {
                    if let Some(target) = scroll_to {
                        let y = ui.max_rect().top()
                            + (target as isize - range.start as isize) as f32 * BROWSE_ROW_HEIGHT;
                        ui.scroll_to_rect(
                            Rect::from_min_size(
                                Pos2::new(ui.max_rect().left(), y),
                                Vec2::new(ui.max_rect().width(), BROWSE_ROW_HEIGHT),
                            ),
                            None,
                        );
                    }
                    for index in range {
                        let entry = &entries[index];
                        let (rect, mut response) = ui.allocate_exact_size(
                            Vec2::new(grid_width, BROWSE_ROW_HEIGHT),
                            Sense::click() - Sense::focusable_noninteractive(),
                        );
                        let dimmed = browse_entry_dimmed(entry, exclude_binary);
                        let selected = selection.as_deref() == Some(entry.path.as_path());
                        let hovered = response.hovered();
                        if selected {
                            ui.painter().rect_filled(
                                rect,
                                CornerRadius::same(RADIUS_ROW),
                                palette.selected_bg,
                            );
                            let bar_rect = Rect::from_min_max(
                                Pos2::new(rect.left(), rect.top() + 3.0),
                                Pos2::new(rect.left() + 2.0, rect.bottom() - 3.0),
                            );
                            ui.painter().rect_filled(
                                bar_rect,
                                CornerRadius::same(1),
                                palette.accent,
                            );
                            if list_focused {
                                widgets::paint_focus_ring(ui, rect, RADIUS_ROW, palette);
                            }
                        } else if hovered {
                            ui.painter().rect_filled(
                                rect,
                                CornerRadius::same(RADIUS_ROW),
                                palette.hover_bg,
                            );
                        }

                        if response.clicked() {
                            selection = Some(entry.path.clone());
                            row_focus_requested = true;
                            ui.memory_mut(|memory| memory.request_focus(list_focus_id));
                        }
                        if response.double_clicked() {
                            selection = Some(entry.path.clone());
                            row_focus_requested = true;
                            ui.memory_mut(|memory| memory.request_focus(list_focus_id));
                            activate = Some(BrowseActivation {
                                path: entry.path.clone(),
                                is_dir: entry.is_dir,
                                binary: entry.binary,
                            });
                        }

                        let category = file_category(&entry.name, entry.is_dir);
                        let icon_rect = Rect::from_center_size(
                            Pos2::new(
                                rect.left() + BROWSE_CELL_PAD + BROWSE_ICON_SIZE * 0.5,
                                rect.center().y,
                            ),
                            Vec2::splat(BROWSE_ICON_SIZE),
                        );
                        paint_browse_type_icon(
                            ui.painter(),
                            icon_rect,
                            category,
                            palette,
                            dimmed,
                        );

                        let name_x = icon_rect.right() + BROWSE_ICON_GAP;
                        let name_color = if dimmed {
                            palette.disabled_text
                        } else if selected || entry.is_dir {
                            palette.text_strong
                        } else {
                            palette.text
                        };
                        let name_galley = widgets::truncated_galley(
                            ui,
                            &entry.name,
                            &name_font,
                            name_color,
                            (name_width - (name_x - rect.left()) - BROWSE_CELL_PAD).max(0.0),
                        );
                        ui.painter().galley(
                            Pos2::new(name_x, rect.center().y - name_galley.size().y * 0.5),
                            name_galley,
                            name_color,
                        );

                        if columns.show_type {
                            let type_rect = Rect::from_min_size(
                                Pos2::new(
                                    type_left,
                                    rect.center().y - BROWSE_TYPE_CHIP_HEIGHT * 0.5,
                                ),
                                Vec2::new(BROWSE_TYPE_CHIP_WIDTH, BROWSE_TYPE_CHIP_HEIGHT),
                            );
                            paint_browse_type_chip(ui, type_rect, category, palette, dimmed);
                        }

                        let meta_color = if dimmed {
                            palette.disabled_text
                        } else {
                            palette.muted
                        };
                        if columns.show_modified {
                            let modified = format_browse_modified(entry.modified);
                            let modified_galley = widgets::truncated_galley(
                                ui,
                                &modified,
                                &meta_font,
                                meta_color,
                                (BROWSE_MODIFIED_WIDTH - 2.0 * BROWSE_CELL_PAD).max(0.0),
                            );
                            ui.painter().galley(
                                Pos2::new(
                                    modified_left + BROWSE_CELL_PAD,
                                    rect.center().y - modified_galley.size().y * 0.5,
                                ),
                                modified_galley,
                                meta_color,
                            );
                        }

                        let size_text = entry
                            .size
                            .map(format_browse_size)
                            .unwrap_or_else(|| "—".to_string());
                        let size_galley = widgets::truncated_galley(
                            ui,
                            &size_text,
                            &meta_font,
                            meta_color,
                            (BROWSE_SIZE_WIDTH - 2.0 * BROWSE_CELL_PAD).max(0.0),
                        );
                        ui.painter().galley(
                            Pos2::new(
                                rect.right() - BROWSE_CELL_PAD - size_galley.size().x,
                                rect.center().y - size_galley.size().y * 0.5,
                            ),
                            size_galley,
                            meta_color,
                        );

                        let kind = category.kind_label();
                        response.widget_info(|| {
                            WidgetInfo::labeled(
                                WidgetType::SelectableLabel,
                                true,
                                format!("{}, {kind}", entry.name),
                            )
                        });
                        let tooltip = if dimmed {
                            format!(
                                "{} — binary file, excluded from search; opening uses its default Windows action",
                                entry.path.display()
                            )
                        } else {
                            entry.path.display().to_string()
                        };
                        response = show_browse_row_tooltip(ui, response, tooltip);
                        if response.hovered() {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }
                    }
                },
            );
        });

        self.selection = selection;
        if row_focus_requested || activate.is_some() || go_up {
            self.focus_pending = true;
        }
        if go_up {
            actions.go_up = true;
        }
        if let Some(activation) = activate {
            actions.activate = Some(activation);
        }
        actions
    }
}

pub fn paint_pane_label(
    ui: &Ui,
    left: f32,
    center_y: f32,
    label: &str,
    active: bool,
    palette: &Palette,
) -> f32 {
    let color = if active {
        palette.accent
    } else {
        palette.muted
    };
    let font = widgets::ui_font(FONT_BUTTON);
    let galley = ui.fonts(|fonts| fonts.layout_no_wrap(label.to_owned(), font, color));
    let width = galley.size().x + 2.0 * SPACE_2;
    let rect = Rect::from_min_size(Pos2::new(left, center_y - 11.0), Vec2::new(width, 22.0));
    if active {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS_CHIP), palette.accent_soft);
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(RADIUS_CHIP),
            Stroke::new(HAIRLINE_WIDTH, palette.accent),
            StrokeKind::Inside,
        );
    }
    ui.painter().galley(
        Pos2::new(left + SPACE_2, center_y - galley.size().y * 0.5),
        galley,
        color,
    );
    rect.right()
}

/// The small discovery chevron used to open and close the Destination pane.
pub fn destination_chevron(
    ui: &mut Ui,
    rect: Rect,
    open: bool,
    palette: &Palette,
    tooltip: &str,
) -> bool {
    let response = ui.interact(rect, ui.id().with("destination_chevron"), Sense::click());
    let hovered = response.hovered();
    let focused = response.has_focus();
    let fill = if response.is_pointer_button_down_on() {
        palette.button_active
    } else if hovered || focused {
        palette.button_hover
    } else {
        Color32::TRANSPARENT
    };
    if fill != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS_CHIP), fill);
    }
    let color = if hovered || focused {
        palette.text_strong
    } else {
        palette.muted
    };
    let center = rect.center();
    let stroke = Stroke::new(1.5_f32, color);
    if open {
        ui.painter().line_segment(
            [
                Pos2::new(center.x + 3.0, center.y - 4.5),
                Pos2::new(center.x - 2.0, center.y),
            ],
            stroke,
        );
        ui.painter().line_segment(
            [
                Pos2::new(center.x - 2.0, center.y),
                Pos2::new(center.x + 3.0, center.y + 4.5),
            ],
            stroke,
        );
    } else {
        ui.painter().line_segment(
            [
                Pos2::new(center.x - 3.0, center.y - 4.5),
                Pos2::new(center.x + 2.0, center.y),
            ],
            stroke,
        );
        ui.painter().line_segment(
            [
                Pos2::new(center.x + 2.0, center.y),
                Pos2::new(center.x - 3.0, center.y + 4.5),
            ],
            stroke,
        );
    }
    if focused {
        widgets::paint_focus_ring(ui, rect, RADIUS_CHIP, palette);
    }
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let response = response.on_hover_text(tooltip);
    response.widget_info(|| {
        WidgetInfo::labeled(
            WidgetType::Button,
            true,
            if open {
                "Close destination pane"
            } else {
                "Open destination pane"
            },
        )
    });
    widgets::activated(ui, &response)
}

pub fn file_category(name: &str, is_dir: bool) -> FileCategory {
    if is_dir {
        return FileCategory::Folder;
    }

    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        ".editorconfig"
            | ".env"
            | ".eslintrc"
            | ".gitattributes"
            | ".gitignore"
            | ".npmrc"
            | ".prettierrc"
    ) {
        return FileCategory::Data;
    }
    if matches!(
        lower.as_str(),
        "authors" | "changelog" | "contributing" | "license" | "licence" | "notice" | "readme"
    ) {
        return FileCategory::Document;
    }
    if matches!(
        lower.as_str(),
        "build"
            | "cmakelists.txt"
            | "dockerfile"
            | "gemfile"
            | "justfile"
            | "makefile"
            | "procfile"
            | "rakefile"
            | "vagrantfile"
    ) {
        return FileCategory::Code;
    }

    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match extension.as_str() {
        "asm" | "bash" | "bat" | "c" | "cc" | "cjs" | "clj" | "cljs" | "cmd" | "cpp" | "cs"
        | "css" | "cxx" | "dart" | "erl" | "ex" | "exs" | "fish" | "fs" | "fsx" | "go" | "gql"
        | "graphql" | "h" | "hh" | "hpp" | "hs" | "htm" | "html" | "java" | "js" | "jsx" | "kt"
        | "kts" | "less" | "lua" | "m" | "mjs" | "mm" | "nim" | "php" | "proto" | "ps1"
        | "psm1" | "py" | "pyw" | "r" | "rb" | "rs" | "sass" | "scala" | "scss" | "sh" | "sol"
        | "sql" | "svelte" | "swift" | "ts" | "tsx" | "vb" | "vim" | "vue" | "wasm" | "zig"
        | "zsh" => FileCategory::Code,
        "adoc" | "doc" | "docx" | "epub" | "key" | "markdown" | "md" | "mdx" | "numbers"
        | "odp" | "ods" | "odt" | "pages" | "pdf" | "ppt" | "pptx" | "rst" | "rtf" | "tex"
        | "txt" | "xls" | "xlsx" => FileCategory::Document,
        "ai" | "avif" | "bmp" | "cr2" | "dng" | "eps" | "fig" | "gif" | "heic" | "heif" | "ico"
        | "jfif" | "jpeg" | "jpg" | "nef" | "png" | "psd" | "raw" | "sketch" | "svg" | "tif"
        | "tiff" | "webp" => FileCategory::Image,
        "3gp" | "aac" | "avi" | "flac" | "flv" | "m4a" | "m4b" | "m4v" | "mid" | "midi" | "mkv"
        | "mov" | "mp3" | "mp4" | "mpeg" | "mpg" | "ogg" | "opus" | "wav" | "webm" | "wma"
        | "wmv" => FileCategory::Media,
        "7z" | "apk" | "bz2" | "cab" | "deb" | "dmg" | "ear" | "gz" | "ipa" | "iso" | "jar"
        | "lz4" | "lzma" | "nupkg" | "rar" | "rpm" | "tar" | "tbz2" | "tgz" | "txz" | "war"
        | "whl" | "xz" | "zip" | "zst" => FileCategory::Archive,
        "arrow" | "avro" | "cfg" | "conf" | "config" | "csv" | "dat" | "db" | "env" | "ini"
        | "json" | "json5" | "jsonc" | "jsonl" | "lock" | "log" | "ndjson" | "orc" | "parquet"
        | "properties" | "sqlite" | "sqlite3" | "toml" | "tsv" | "xml" | "xsd" | "xsl" | "yaml"
        | "yml" => FileCategory::Data,
        "a" | "app" | "appimage" | "appx" | "bin" | "bundle" | "class" | "com" | "dll"
        | "dylib" | "elf" | "exe" | "lib" | "msi" | "msix" | "o" | "obj" | "out" | "pdb" | "so"
        | "sys" => FileCategory::Executable,
        _ => FileCategory::Other,
    }
}

pub fn browse_type_tone(category: FileCategory, palette: &Palette, disabled: bool) -> TypeTone {
    if disabled {
        TypeTone {
            fg: palette.disabled_text,
            bg: palette.disabled_bg,
        }
    } else {
        category.tone(palette)
    }
}

pub fn paint_browse_type_icon(
    painter: &Painter,
    rect: Rect,
    category: FileCategory,
    palette: &Palette,
    disabled: bool,
) {
    let tone = browse_type_tone(category, palette, disabled);
    painter.rect_filled(rect, CornerRadius::same(RADIUS_CHIP), tone.bg);

    if category == FileCategory::Folder {
        let left = rect.left() + 4.0;
        let right = rect.right() - 4.0;
        let top = rect.top() + 4.5;
        let bottom = rect.bottom() - 4.5;
        let tab = Rect::from_min_max(Pos2::new(left, top + 0.5), Pos2::new(left + 6.0, top + 5.0));
        let body = Rect::from_min_max(Pos2::new(left, top + 3.0), Pos2::new(right, bottom));
        painter.rect_filled(tab, CornerRadius::same(1), tone.fg);
        painter.rect_filled(body, CornerRadius::same(2), tone.fg);
        painter.line_segment(
            [
                Pos2::new(left + 2.5, top + 6.0),
                Pos2::new(right - 2.5, top + 6.0),
            ],
            Stroke::new(1.0_f32, tone.bg),
        );
    } else {
        let left = rect.left() + 5.0;
        let right = rect.right() - 5.0;
        let top = rect.top() + 4.0;
        let bottom = rect.bottom() - 4.0;
        let fold = 5.0;
        let body = vec![
            Pos2::new(left, top),
            Pos2::new(right - fold, top),
            Pos2::new(right, top + fold),
            Pos2::new(right, bottom),
            Pos2::new(left, bottom),
        ];
        painter.add(egui::Shape::convex_polygon(body, tone.fg, Stroke::NONE));
        let folded_corner = vec![
            Pos2::new(right - fold, top),
            Pos2::new(right, top + fold),
            Pos2::new(right - fold, top + fold),
        ];
        painter.add(egui::Shape::convex_polygon(
            folded_corner,
            tone.fg.gamma_multiply(0.72),
            Stroke::NONE,
        ));
        painter.line_segment(
            [
                Pos2::new(left + 2.5, top + 7.0),
                Pos2::new(right - 2.5, top + 7.0),
            ],
            Stroke::new(1.0_f32, tone.bg),
        );
        painter.line_segment(
            [
                Pos2::new(left + 2.5, top + 10.0),
                Pos2::new(right - 3.5, top + 10.0),
            ],
            Stroke::new(1.0_f32, tone.bg),
        );
    }
}

pub fn paint_browse_type_chip(
    ui: &Ui,
    rect: Rect,
    category: FileCategory,
    palette: &Palette,
    disabled: bool,
) {
    let tone = browse_type_tone(category, palette, disabled);
    ui.painter()
        .rect_filled(rect, CornerRadius::same(RADIUS_CHIP), tone.bg);
    let font = widgets::ui_font(FONT_SMALL);
    let galley = widgets::truncated_galley(
        ui,
        category.label(),
        &font,
        tone.fg,
        (rect.width() - 2.0 * SPACE_2).max(0.0),
    );
    ui.painter().galley(
        Pos2::new(
            rect.left() + SPACE_2,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        tone.fg,
    );
}

pub fn browse_stat_chip_width(galley: &Galley) -> f32 {
    galley.size().x + BROWSE_STAT_DOT + BROWSE_STAT_DOT_GAP + 2.0 * BROWSE_STAT_PAD_X
}

pub fn paint_browse_stat_chip(
    ui: &Ui,
    left: f32,
    center_y: f32,
    galley: Arc<Galley>,
    tone: TypeTone,
) -> f32 {
    let width = browse_stat_chip_width(&galley);
    let rect = Rect::from_min_size(
        Pos2::new(left, center_y - BROWSE_STAT_HEIGHT * 0.5),
        Vec2::new(width, BROWSE_STAT_HEIGHT),
    );
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(RADIUS_CHIP), tone.bg);
    painter.circle_filled(
        Pos2::new(left + BROWSE_STAT_PAD_X + BROWSE_STAT_DOT * 0.5, center_y),
        BROWSE_STAT_DOT * 0.5,
        tone.fg,
    );
    painter.galley(
        Pos2::new(
            left + BROWSE_STAT_PAD_X + BROWSE_STAT_DOT + BROWSE_STAT_DOT_GAP,
            center_y - galley.size().y * 0.5,
        ),
        galley,
        tone.fg,
    );
    width
}

pub fn sort_browse_entries(entries: &mut [BrowseEntry], sort: BrowseSort) {
    entries.sort_by(|a, b| {
        let group_order = b.is_dir.cmp(&a.is_dir);
        if group_order != Ordering::Equal {
            return group_order;
        }

        let primary = match sort.column {
            BrowseColumn::Name => {
                let order = natural_name_cmp(&a.name, &b.name);
                if sort.descending {
                    order.reverse()
                } else {
                    order
                }
            }
            BrowseColumn::Type => {
                let order = file_category(&a.name, a.is_dir).cmp(&file_category(&b.name, b.is_dir));
                if sort.descending {
                    order.reverse()
                } else {
                    order
                }
            }
            BrowseColumn::Modified => match (a.modified, b.modified) {
                (Some(a_time), Some(b_time)) => {
                    let order = a_time.cmp(&b_time);
                    if sort.descending {
                        order.reverse()
                    } else {
                        order
                    }
                }
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            },
            BrowseColumn::Size => match (a.size, b.size) {
                (Some(a_size), Some(b_size)) => {
                    let order = a_size.cmp(&b_size);
                    if sort.descending {
                        order.reverse()
                    } else {
                        order
                    }
                }
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            },
        };

        primary
            .then_with(|| natural_name_cmp(&a.name, &b.name))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    });
}

/// Case-insensitive natural ordering: digit runs compare by numeric value, so
/// `file10` follows `file2`.
pub fn natural_name_cmp(a: &str, b: &str) -> Ordering {
    let a: Vec<char> = a.to_lowercase().chars().collect();
    let b: Vec<char> = b.to_lowercase().chars().collect();
    let mut i = 0;
    let mut j = 0;
    loop {
        if i == a.len() || j == b.len() {
            return a.len().cmp(&b.len());
        }
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let a_start = i;
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            let b_start = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let mut a_digits = a_start;
            while a_digits < i && a[a_digits] == '0' {
                a_digits += 1;
            }
            let mut b_digits = b_start;
            while b_digits < j && b[b_digits] == '0' {
                b_digits += 1;
            }
            let a_len = i - a_digits;
            let b_len = j - b_digits;
            match a_len.cmp(&b_len) {
                Ordering::Equal => {
                    for offset in 0..a_len {
                        match a[a_digits + offset].cmp(&b[b_digits + offset]) {
                            Ordering::Equal => {}
                            other => return other,
                        }
                    }
                }
                other => return other,
            }
            continue;
        }
        match a[i].cmp(&b[j]) {
            Ordering::Equal => {
                i += 1;
                j += 1;
            }
            other => return other,
        }
    }
}

pub fn format_count(value: u64) -> String {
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

pub fn format_browse_group(count: u64, singular: &str) -> String {
    let label = if count == 1 {
        singular.to_string()
    } else {
        format!("{singular}s")
    };
    format!("{} {label}", format_count(count))
}

pub fn format_browse_counts(folders: u64, files: u64) -> String {
    format!(
        "{} · {}",
        format_browse_group(folders, "folder"),
        format_browse_group(files, "file")
    )
}

pub fn format_browse_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let units = ["KB", "MB", "GB", "TB"];
    let mut value = bytes as f64 / 1024.0;
    let mut unit = units[0];
    for next in units.iter().skip(1) {
        if value < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    format!("{value:.1} {unit}")
}

pub fn format_browse_modified(time: Option<SystemTime>) -> String {
    time.map(format_local_time)
        .unwrap_or_else(|| "—".to_string())
}

#[cfg(windows)]
pub fn format_local_time(time: SystemTime) -> String {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    use windows_sys::Win32::System::Time::FileTimeToSystemTime;

    let Ok(duration) = time.duration_since(UNIX_EPOCH) else {
        return "—".to_string();
    };
    let intervals = duration
        .as_secs()
        .saturating_mul(10_000_000)
        .saturating_add(u64::from(duration.subsec_nanos()) / 100)
        .saturating_add(116_444_736_000_000_000);
    let file_time = FILETIME {
        dwLowDateTime: intervals as u32,
        dwHighDateTime: (intervals >> 32) as u32,
    };
    let mut local = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut system = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    // SAFETY: both pointers reference initialized, writable stack values and
    // the FILETIME layout is the documented 100ns interval representation.
    let converted = unsafe {
        FileTimeToLocalFileTime(&file_time, &mut local) != 0
            && FileTimeToSystemTime(&local, &mut system) != 0
    };
    if !converted {
        return "—".to_string();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        system.wYear, system.wMonth, system.wDay, system.wHour, system.wMinute
    )
}

#[cfg(not(windows))]
pub fn format_local_time(_time: SystemTime) -> String {
    "—".to_string()
}

pub fn count_active_filters(
    file_name: &str,
    fuzzy_file_names: bool,
    include_globs: &str,
    exclude_globs: &str,
    search_hidden: bool,
    respect_gitignore: bool,
    exclude_binary: bool,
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
    if !exclude_binary {
        count += 1;
    }
    count
}

pub fn canonical_root(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() {
        return Err("Enter a search folder.".to_string());
    }
    let path = PathBuf::from(raw);
    let metadata = std::fs::metadata(&path).map_err(|err| {
        format!(
            "Search folder not found or inaccessible: {} ({err})",
            path.display()
        )
    })?;
    if !metadata.is_dir() {
        return Err(format!("Search path is not a folder: {}", path.display()));
    }
    let canonical = std::fs::canonicalize(&path)
        .unwrap_or_else(|_| std::path::absolute(&path).unwrap_or_else(|_| path.clone()));
    Ok(strip_verbatim_prefix(canonical))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listing(name: &str) -> BrowseListing {
        BrowseListing {
            entries: vec![BrowseEntry {
                path: PathBuf::from(name),
                name: name.to_string(),
                is_dir: false,
                binary: false,
                modified: None,
                size: Some(1),
            }],
            errors: 0,
        }
    }

    #[test]
    fn narrow_panes_hide_type_then_modified() {
        let wide = column_visibility(700.0);
        assert!(wide.show_type && wide.show_modified);
        let medium = column_visibility(500.0);
        assert!(!medium.show_type && medium.show_modified);
        let narrow = column_visibility(300.0);
        assert!(!narrow.show_type && !narrow.show_modified);
    }

    #[test]
    fn stale_listing_generations_are_rejected() {
        let mut pane = FilePane::new(PaneId::Destination);
        pane.generation = 4;
        assert!(!pane.apply_listing_message(3, listing("old.txt")));
        assert!(pane.entries.is_empty(), "stale listing must not be applied");
        assert!(pane.apply_listing_message(4, listing("new.txt")));
        assert_eq!(pane.entries.len(), 1);
        assert_eq!(pane.entries[0].name, "new.txt");
    }

    #[test]
    fn source_and_destination_panes_keep_independent_state() {
        let mut source = FilePane::new(PaneId::Source);
        let destination = FilePane::new(PaneId::Destination);
        source.root = Some(PathBuf::from("source"));
        source.sort = BrowseSort {
            column: BrowseColumn::Name,
            descending: false,
        };
        source.selection = Some(PathBuf::from("source/a.txt"));
        let mut destination = destination;
        destination.root = Some(PathBuf::from("destination"));
        assert_ne!(source.root, destination.root);
        assert_ne!(source.sort, destination.sort);
        assert!(destination.selection.is_none());
        assert_ne!(source.list_focus_id(), destination.list_focus_id());
        assert_ne!(source.id.scroll_id(), destination.id.scroll_id());
    }
}

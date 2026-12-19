use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Button, Checkbox, Color32, Context, DragValue, FontFamily, FontId, Key, Label,
    Layout, Margin, RichText, ScrollArea, Sense, TextEdit, Theme, Ui,
};
use rg_search_core::{
    CaseMode, ContentOptions, FileCache, FileSearchResult, MatchMode, ResultLine, SearchControl,
    SearchOptions, SearchPlan, SearchSummary,
};

use crate::open::{open_with_default, ResolvedEditor};
use crate::settings::{strip_quotes, strip_verbatim_prefix, Startup};
use crate::theme::{self, Palette};

const CODE_FONT_SIZE: f32 = 13.0;
const HEADER_FONT_SIZE: f32 = 13.0;
const GUTTER_LEFT_PAD: f32 = 4.0;
const GUTTER_TEXT_GAP: f32 = 10.0;
const MAX_MESSAGES_PER_FRAME: usize = 512;

#[derive(Default)]
struct ControlActions {
    start_search: bool,
    cancel_search: bool,
    open_selected: bool,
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

#[derive(Clone, Copy, Debug)]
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

struct OpenTarget {
    path: PathBuf,
    line: u64,
    column: u64,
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
    rows: Vec<RowRef>,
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

    editor: Option<ResolvedEditor>,
    dark: bool,
    palette: Palette,
    window_theme_applied: Option<bool>,
}

impl UltimateSearchApp {
    pub fn new(cc: &eframe::CreationContext<'_>, startup: Startup) -> Self {
        theme::configure(&cc.egui_ctx);
        let dark = cc
            .egui_ctx
            .system_theme()
            .map_or_else(theme::windows_is_dark, |theme| theme == Theme::Dark);
        let palette = Palette::for_dark(dark);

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
            rows: Vec::new(),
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
            editor: startup.editor,
            dark,
            palette,
            window_theme_applied: None,
        };
        if startup.auto_start {
            app.start_search();
        }
        app
    }

    fn sync_theme(&mut self, ctx: &Context) {
        let dark = ctx.theme() == Theme::Dark;
        if dark != self.dark {
            self.dark = dark;
            self.palette = Palette::for_dark(dark);
        }
        if self.window_theme_applied != Some(dark) {
            ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if dark {
                egui::SystemTheme::Dark
            } else {
                egui::SystemTheme::Light
            }));
            self.window_theme_applied = Some(dark);
        }
    }

    fn set_error(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
        self.notice = None;
    }

    fn cancel_active(&mut self) {
        if let Some(active) = &self.active {
            active.control.cancel();
        }
    }

    fn start_search(&mut self) {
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

        let plan = match SearchPlan::new(options) {
            Ok(plan) => plan,
            Err(err) => {
                self.set_error(err.to_string());
                return;
            }
        };

        if let Some(active) = self.active.take() {
            active.control.cancel();
        }
        self.files.clear();
        self.rows.clear();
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
                let summary = plan.run(Some(&cache), &worker_control, 0, |result| {
                    sender.send(SearchMessage::File(result)).is_ok()
                });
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
            }
            Err(err) => {
                self.set_error(format!("Could not start the search worker: {err}"));
            }
        }
    }

    fn poll_search(&mut self) {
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

        for message in messages {
            match message {
                SearchMessage::File(file) => self.append_file(file),
                SearchMessage::Done(summary) => {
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
            }
        }
    }

    fn append_file(&mut self, file: Arc<FileSearchResult>) {
        if file.matched_lines == 0 || file.blocks.is_empty() {
            return;
        }
        let file_index = self.files.len();
        if file_index > 0 {
            self.rows.push(RowRef::Spacer);
        }
        self.rows.push(RowRef::Header(file_index));
        for (block_index, block) in file.blocks.iter().enumerate() {
            if block_index > 0 {
                self.rows.push(RowRef::Gap);
            }
            for line_index in 0..block.lines.len() {
                self.rows.push(RowRef::Line {
                    file: file_index,
                    block: block_index,
                    line: line_index,
                });
            }
        }
        self.max_line_number_digits = self
            .max_line_number_digits
            .max(max_digits_for_result(&file));
        self.files.push(file);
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

    fn status_text(&self) -> Option<String> {
        if let Some(active) = &self.active {
            let scanned = active.control.files_scanned();
            let matched = active.control.files_matched();
            let hits = active.control.hits();
            let mut text = format!(
                "Searching {} files for {}",
                format_count(scanned),
                active.query.describe()
            );
            if hits > 0 {
                text.push_str(&format!(
                    " — {} hits in {} files",
                    format_count(hits),
                    format_count(matched)
                ));
            }
            return Some(text);
        }

        let summary = self.last_summary.as_ref()?;
        let query = self.last_query.as_ref()?;
        let mut text = if summary.cancelled {
            format!(
                "Stopped after {} files for {}",
                format_count(summary.files_scanned),
                query.describe()
            )
        } else {
            format!(
                "Searched {} files for {}",
                format_count(summary.files_scanned),
                query.describe()
            )
        };
        if summary.hits > 0 {
            text.push_str(&format!(
                " — {} hits in {} files",
                format_count(summary.hits),
                format_count(summary.files_matched)
            ));
        } else if !summary.cancelled {
            text.push_str(" — no matches");
        }
        if summary.errors > 0 {
            text.push_str(&format!(" · {} unreadable", format_count(summary.errors)));
        }
        text.push_str(&format!(" · {:.2} s", summary.elapsed.as_secs_f64()));
        Some(text)
    }

    fn render_controls(&mut self, ui: &mut Ui) -> ControlActions {
        let mut actions = ControlActions::default();
        ui.spacing_mut().item_spacing.y = 4.0;

        ui.horizontal(|ui| {
            ui.label("Find:");
            let button_space = 238.0;
            let field_width = (ui.available_width() - button_space).max(140.0);
            let response = ui.add_sized(
                [field_width, 22.0],
                TextEdit::singleline(&mut self.pattern)
                    .hint_text("Search text (literal, regex, or fuzzy)"),
            );
            let enter = ui.input(|i| i.key_pressed(Key::Enter));
            if (response.has_focus() || response.lost_focus()) && enter {
                actions.start_search = true;
            }
            if self.focus_search {
                response.request_focus();
                self.focus_search = false;
            }
            if ui.add_sized([74.0, 22.0], Button::new("Search")).clicked() {
                actions.start_search = true;
            }
            if ui
                .add_enabled(
                    self.active.is_some(),
                    Button::new(egui::RichText::new("Cancel")),
                )
                .clicked()
            {
                actions.cancel_search = true;
            }
            if ui
                .add_enabled(self.selection.is_some(), Button::new("Open"))
                .on_hover_text("Open the selected hit in your editor")
                .clicked()
            {
                actions.open_selected = true;
            }
        });

        ui.horizontal(|ui| {
            ui.label("In:");
            let field_width = (ui.available_width() - 90.0).max(140.0);
            let response = ui.add_sized(
                [field_width, 22.0],
                TextEdit::singleline(&mut self.root).hint_text("Search folder"),
            );
            let enter = ui.input(|i| i.key_pressed(Key::Enter));
            if (response.has_focus() || response.lost_focus()) && enter {
                actions.start_search = true;
            }
            if ui.button("Browse...").clicked() {
                let mut dialog = rfd::FileDialog::new().set_title("Choose a search folder");
                let current = Path::new(strip_quotes(self.root.trim()));
                if current.is_dir() {
                    dialog = dialog.set_directory(current);
                }
                if let Some(folder) = dialog.pick_folder() {
                    self.root = folder.display().to_string();
                }
            }
        });

        ui.horizontal_wrapped(|ui| {
            let was_regex = self.regex;
            let was_fuzzy = self.fuzzy_content;
            ui.checkbox(&mut self.regex, "Regex");
            ui.checkbox(&mut self.fuzzy_content, "Fuzzy content");
            if self.regex && !was_regex {
                self.fuzzy_content = false;
            }
            if self.fuzzy_content && !was_fuzzy {
                self.regex = false;
            }

            ui.separator();
            let was_case = self.case_sensitive;
            let was_smart = self.smart_case;
            ui.checkbox(&mut self.case_sensitive, "Case sensitive");
            ui.checkbox(&mut self.smart_case, "Smart case");
            if self.case_sensitive && !was_case {
                self.smart_case = false;
            }
            if self.smart_case && !was_smart {
                self.case_sensitive = false;
            }

            ui.separator();
            ui.add_enabled(
                !self.fuzzy_content,
                Checkbox::new(&mut self.whole_word, "Whole word"),
            );
            ui.separator();
            ui.label("Context:");
            ui.add(
                DragValue::new(&mut self.context_lines)
                    .range(0..=50)
                    .speed(1),
            );
            ui.label("lines");
        });

        ui.horizontal_wrapped(|ui| {
            ui.label("File name:");
            ui.add_sized(
                [280.0, 22.0],
                TextEdit::singleline(&mut self.file_name).hint_text("*.rs; utils"),
            );
            ui.checkbox(&mut self.fuzzy_file_names, "Fuzzy file names");
            ui.separator();
            ui.label("Include:");
            ui.add_sized(
                [220.0, 22.0],
                TextEdit::singleline(&mut self.include_globs).hint_text("*.rs; *.toml"),
            );
        });

        ui.horizontal_wrapped(|ui| {
            ui.label("Exclude:");
            ui.add_sized(
                [280.0, 22.0],
                TextEdit::singleline(&mut self.exclude_globs).hint_text("target; node_modules"),
            );
            ui.separator();
            ui.checkbox(&mut self.search_hidden, "Search hidden files");
            ui.checkbox(&mut self.respect_gitignore, "Respect .gitignore");
            ui.separator();
            let editor_label = self
                .editor
                .as_ref()
                .map_or("system default", |editor| editor.label.as_str());
            ui.label(RichText::new(format!("Open with: {editor_label}")).color(self.palette.muted))
                .on_hover_text(
                    "Override with [Editor] Command in UltimateSearch.ini next to the app.",
                );
        });

        actions
    }

    fn render_results(&mut self, ui: &mut Ui) -> Option<Selection> {
        let active = self.active.is_some();
        let status = self.status_text();
        ui.horizontal(|ui| {
            if active {
                ui.add(egui::Spinner::new());
            }
            if let Some(status) = &status {
                ui.add(Label::new(RichText::new(status).color(self.palette.text)).truncate());
            }
        });
        if let Some(warning) = &self.settings_warning {
            ui.colored_label(self.palette.error, warning);
        }
        if let Some(error) = &self.error {
            ui.colored_label(self.palette.error, error);
        }
        if let Some(notice) = &self.notice {
            ui.colored_label(self.palette.muted, notice);
        }
        ui.add_space(4.0);

        if self.rows.is_empty() {
            if !active {
                if let Some(summary) = &self.last_summary {
                    if summary.hits == 0 {
                        let message = if summary.errors > 0 {
                            format!(
                                "No matches. {} files could not be read.",
                                format_count(summary.errors)
                            )
                        } else {
                            "No matches found.".to_string()
                        };
                        centered_hint(ui, self.palette, &message);
                    }
                } else if self.error.is_none() {
                    centered_hint(
                        ui,
                        self.palette,
                        "Enter search text, choose a folder, and press Enter.",
                    );
                }
            }
            return None;
        }

        let code_font = FontId::new(CODE_FONT_SIZE, FontFamily::Monospace);
        let header_font = FontId::new(HEADER_FONT_SIZE, FontFamily::Proportional);
        let (row_height, char_width) = ui.fonts(|fonts| {
            let code_height = fonts.row_height(&code_font);
            let header_height = fonts.row_height(&header_font);
            (
                (code_height.max(header_height) + 4.0).max(18.0),
                fonts.glyph_width(&code_font, '0'),
            )
        });
        let max_digits = self.max_line_number_digits.max(2);
        let gutter_width = (max_digits + 1) as f32 * char_width;
        let scroll_to_top = self.scroll_to_top;
        self.scroll_to_top = false;
        let available_height = ui.available_height();

        let files = &self.files;
        let rows = &self.rows;
        let palette = self.palette;
        let mut selection = self.selection;
        let mut open_request = None;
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
                            palette,
                            &code_font,
                            &header_font,
                            row_height,
                            gutter_width,
                            max_digits,
                            &mut selection,
                            &mut open_request,
                        );
                    }
                },
            );
        });
        self.selection = selection;
        open_request
    }
}

impl eframe::App for UltimateSearchApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.sync_theme(ctx);
        self.poll_search();
        if self.active.is_some() && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.cancel_active();
        }

        let mut actions = ControlActions::default();
        egui::TopBottomPanel::top("search_controls")
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(self.palette.panel_bg)
                    .inner_margin(Margin::same(8)),
            )
            .show(ctx, |ui| {
                actions = self.render_controls(ui);
            });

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
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(self.palette.results_bg)
                    .inner_margin(Margin::symmetric(8, 6)),
            )
            .show(ctx, |ui| {
                open_request = self.render_results(ui);
            });

        if let Some(selection) = open_request {
            self.open_selection(selection);
        }

        if self.active.is_some() {
            ctx.request_repaint_after(Duration::from_millis(40));
        }
    }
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

fn centered_hint(ui: &mut Ui, palette: Palette, message: &str) {
    let available = ui.available_height().max(0.0);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), available),
        Layout::top_down(Align::Center),
        |ui| {
            ui.add_space((available * 0.22).clamp(16.0, 160.0));
            ui.add(Label::new(RichText::new(message).color(palette.muted)));
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_result_row(
    ui: &mut Ui,
    row: RowRef,
    row_index: usize,
    files: &[Arc<FileSearchResult>],
    palette: Palette,
    code_font: &FontId,
    header_font: &FontId,
    row_height: f32,
    gutter_width: f32,
    max_digits: usize,
    selection: &mut Option<Selection>,
    open_request: &mut Option<Selection>,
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
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), row_height), sense);
        let selected = row_selection.is_some_and(|selected| *selection == Some(selected));
        if selected {
            ui.painter().rect_filled(rect, 0.0, palette.selection_bg);
        } else if selectable && response.hovered() {
            ui.painter().rect_filled(rect, 0.0, palette.hover_bg);
        }
        if let Some(selected) = row_selection {
            if response.clicked() {
                *selection = Some(selected);
            }
            if response.double_clicked() {
                *selection = Some(selected);
                *open_request = Some(selected);
            }
        }

        let text_y = |height: f32| rect.top() + ((row_height - height) * 0.5).max(0.0);
        match row {
            RowRef::Header(file_index) => {
                if let Some(file) = files.get(file_index) {
                    let mut path = file.path.display().to_string();
                    path.push(':');
                    let job = egui::text::LayoutJob::simple_singleline(
                        path,
                        header_font.clone(),
                        palette.header,
                    );
                    let galley = ui.fonts(|fonts| fonts.layout_job(job));
                    let pos = egui::pos2(rect.left() + GUTTER_LEFT_PAD, text_y(galley.size().y));
                    ui.painter().galley(pos, galley, palette.header);
                }
            }
            RowRef::Line { file, block, line } => {
                if let Some(file) = files.get(file) {
                    if let Some(block) = file.blocks.get(block) {
                        if let Some(line) = block.lines.get(line) {
                            let mut gutter_text =
                                format!("{:>width$}", line.number, width = max_digits);
                            if line.is_match {
                                gutter_text.push(':');
                            }
                            let gutter_job = egui::text::LayoutJob::simple_singleline(
                                gutter_text,
                                code_font.clone(),
                                palette.muted,
                            );
                            let gutter = ui.fonts(|fonts| fonts.layout_job(gutter_job));
                            let gutter_pos =
                                egui::pos2(rect.left() + GUTTER_LEFT_PAD, text_y(gutter.size().y));
                            ui.painter().galley(gutter_pos, gutter, palette.muted);

                            let (display, spans) = expand_tabs(&line.text, &line.spans, 4);
                            let job = code_layout_job(
                                &display,
                                &spans,
                                code_font,
                                palette.text,
                                palette.highlight_bg,
                            );
                            let galley = ui.fonts(|fonts| fonts.layout_job(job));
                            let text_pos = egui::pos2(
                                rect.left() + GUTTER_LEFT_PAD + gutter_width + GUTTER_TEXT_GAP,
                                text_y(galley.size().y),
                            );
                            ui.painter().galley(text_pos, galley, palette.text);
                        }
                    }
                }
            }
            RowRef::Gap => {
                let job = egui::text::LayoutJob::simple_singleline(
                    format!("{:>width$}", "..", width = max_digits),
                    code_font.clone(),
                    palette.gap,
                );
                let galley = ui.fonts(|fonts| fonts.layout_job(job));
                let pos = egui::pos2(rect.left() + GUTTER_LEFT_PAD, text_y(galley.size().y));
                ui.painter().galley(pos, galley, palette.gap);
            }
            RowRef::Spacer => {}
        }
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
        color: text_color,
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
        let (display, spans) = expand_tabs("\tneedle", &[1..7], 4);
        assert_eq!(display, "    needle");
        assert_eq!(spans, vec![4..10]);

        let (display, spans) = expand_tabs("ab\tneedle", &[3..9], 4);
        assert_eq!(display, "ab  needle");
        assert_eq!(spans, vec![4..10]);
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
}

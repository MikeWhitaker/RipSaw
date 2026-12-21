use std::sync::Arc;

use eframe::egui::widgets::text_edit::TextEditState;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, Direction, DragValue, Event,
    EventFilter, FontId, Galley, Key, Layout, Margin, Pos2, Rect, Response, Sense, Stroke,
    StrokeKind, TextEdit, Ui, UiBuilder, Vec2, WidgetInfo, WidgetType,
};

use crate::suggestions::Suggestion;
use crate::theme::{
    Palette, BUTTON_PAD_X, CHIP_HEIGHT, CHIP_ICON_GAP, CHIP_ICON_SLOT, CHIP_PAD_X, CONTROL_HEIGHT,
    FIELD_PAD_X, FOCUS_RING_EXPAND, FOCUS_RING_WIDTH, FONT_BUTTON, FONT_SMALL, FONT_UI,
    HAIRLINE_WIDTH, KEY_CAP_HEIGHT, RADIUS_CHIP, RADIUS_CONTROL, SPACE_1, SPACE_2,
};

const SEGMENT_GAP: f32 = 2.0;
const CHEVRON_HALF: f32 = 4.0;
const CHECK_SIZE: f32 = 9.0;
const KEY_CAP_PAD_X: f32 = 6.0;
const KEY_HINT_GAP: f32 = 6.0;
const KEY_PAIR_GAP: f32 = 16.0;
const KEYCAP_RIGHT_PAD: f32 = 4.0;
const KEYCAP_GAP: f32 = 6.0;

/// Per-field inline-completion state kept by the app between frames.
#[derive(Default)]
pub struct FieldCompletionState {
    dismissed_value: Option<String>,
    ghost_visible: bool,
    shown_value: String,
    shown_candidate: Option<String>,
    was_focused: bool,
}

/// The fields' live completion state lives in the app; the widget owns the
/// visual/keyboard interaction and only mutates this small per-field record.
fn keycap_size(ui: &Ui, label: &str, font: &FontId) -> Vec2 {
    let text = layout_text(ui, label, font, Color32::WHITE);
    Vec2::new(text.size().x + 2.0 * KEY_CAP_PAD_X, KEY_CAP_HEIGHT)
}

fn paint_keycap(
    ui: &Ui,
    rect: Rect,
    label: &str,
    font: &FontId,
    text_color: Color32,
    palette: &Palette,
) {
    ui.painter().rect(
        rect,
        CornerRadius::same(RADIUS_CHIP),
        palette.field_bg,
        Stroke::new(HAIRLINE_WIDTH, palette.border),
        StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        font.clone(),
        text_color,
    );
}

fn consume_plain_tab(ui: &Ui) -> bool {
    let mut consumed = false;
    ui.input_mut(|input| {
        input.events.retain(|event| {
            if let Event::Key {
                key: Key::Tab,
                pressed: true,
                modifiers,
                ..
            } = event
            {
                if modifiers.is_none() {
                    consumed = true;
                    return false;
                }
            }
            true
        });
    });
    consumed
}

fn consume_escape_events(ui: &Ui) {
    ui.input_mut(|input| {
        input.events.retain(|event| {
            !matches!(
                event,
                Event::Key {
                    key: Key::Escape,
                    pressed: true,
                    ..
                }
            )
        });
    });
}

/// The two visual weights used by the action buttons.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ButtonRole {
    Primary,
    Secondary,
}

pub fn ui_font(size: f32) -> FontId {
    FontId::proportional(size)
}

fn control_id(ui: &Ui, kind: &str, salt: impl std::hash::Hash) -> egui::Id {
    ui.id().with((kind, salt))
}

/// True when a custom button/chip has been clicked or activated from the keyboard.
pub fn activated(ui: &Ui, response: &Response) -> bool {
    if response.clicked() {
        return true;
    }
    response.has_focus()
        && ui.input(|input| input.key_pressed(Key::Enter) || input.key_pressed(Key::Space))
}

pub fn paint_focus_ring(ui: &Ui, rect: Rect, radius: u8, palette: &Palette) {
    let ring_rect = rect.expand(FOCUS_RING_EXPAND);
    ui.painter().rect_stroke(
        ring_rect,
        CornerRadius::same(radius.saturating_add(2)),
        Stroke::new(FOCUS_RING_WIDTH, palette.focus_ring),
        StrokeKind::Inside,
    );
}

fn layout_text(ui: &Ui, text: &str, font: &FontId, color: Color32) -> Arc<Galley> {
    ui.fonts(|fonts| fonts.layout_no_wrap(text.to_owned(), font.clone(), color))
}

pub fn truncated_galley(
    ui: &Ui,
    text: &str,
    font: &FontId,
    color: Color32,
    max_width: f32,
) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font.clone(), color);
    job.wrap.max_width = max_width.max(0.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    ui.fonts(|fonts| fonts.layout_job(job))
}

fn paint_centered_text(
    ui: &Ui,
    rect: Rect,
    text: &str,
    font: &FontId,
    color: Color32,
    max_width: f32,
) {
    let galley = truncated_galley(ui, text, font, color, max_width);
    let pos = rect.center() - galley.size() * 0.5;
    ui.painter().galley(pos, galley, color);
}

fn pointer_if_hovered(ui: &Ui, response: &Response, enabled: bool) {
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
}

fn with_tooltip(response: Response, tooltip: Option<&str>) -> Response {
    match tooltip {
        Some(text) if !text.is_empty() => response.on_hover_text(text),
        _ => response,
    }
}

/// Stable ID for one of the app's five text fields. The app uses these IDs to
/// route focus shortcuts and list-to-field handoffs, so they must not depend on
/// the current UI nesting depth.
pub fn text_field_id(key: &'static str) -> egui::Id {
    egui::Id::new(("ripsaw_text_field", key))
}

/// Select a field's entire value once focus has been requested. The selection
/// is applied to the persisted `TextEdit` state and becomes visible next frame.
pub fn select_all_text(ui: &Ui, id: egui::Id, chars: usize) {
    let mut state = TextEditState::load(ui.ctx(), id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::two(
            egui::text::CCursor::new(0),
            egui::text::CCursor::new(chars),
        )));
    state.store(ui.ctx(), id);
}

/// Put the caret at the end of a field, used when a list hands text to Find.
pub fn caret_to_end(ui: &Ui, id: egui::Id, chars: usize) {
    let mut state = TextEditState::load(ui.ctx(), id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(egui::text::CCursorRange::one(
            egui::text::CCursor::new(chars),
        )));
    state.store(ui.ctx(), id);
}

/// A compact text button for menus, sized from its label.
pub fn menu_bar_item(ui: &mut Ui, label: &str, palette: &Palette) -> Response {
    let font = ui_font(FONT_BUTTON);
    let text = layout_text(ui, label, &font, palette.text);
    let size = Vec2::new(text.size().x + 2.0 * SPACE_2, CHIP_HEIGHT);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let hovered = response.hovered();
    let pressed = response.is_pointer_button_down_on();
    let focused = response.has_focus();
    let fill = if pressed {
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
    let color = if hovered || pressed || focused {
        palette.text_strong
    } else {
        palette.text
    };
    let text = layout_text(ui, label, &font, color);
    let pos = Pos2::new(rect.left() + SPACE_2, rect.center().y - text.size().y * 0.5);
    ui.painter().galley(pos, text, color);
    if focused {
        paint_focus_ring(ui, rect, RADIUS_CHIP, palette);
    }
    pointer_if_hovered(ui, &response, true);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, label));
    response
}

/// An action button sized from its label, for dialogs and compact rows.
pub fn sized_button(
    ui: &mut Ui,
    label: &str,
    role: ButtonRole,
    enabled: bool,
    palette: &Palette,
    tooltip: Option<&str>,
) -> Response {
    let text = layout_text(ui, label, &ui_font(FONT_BUTTON), Color32::WHITE);
    let width = (text.size().x + 2.0 * BUTTON_PAD_X).max(64.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, CONTROL_HEIGHT), Sense::hover());
    action_button(ui, rect, label, role, enabled, palette, tooltip)
}

/// A primary or secondary action button with fixed geometry and explicit states.
pub fn action_button(
    ui: &mut Ui,
    rect: Rect,
    label: &str,
    role: ButtonRole,
    enabled: bool,
    palette: &Palette,
    tooltip: Option<&str>,
) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.interact(rect, control_id(ui, "action", label), sense);
    let hovered = enabled && response.hovered();
    let pressed = enabled && response.is_pointer_button_down_on();

    let (fill, stroke, text_color) = if !enabled {
        (palette.disabled_bg, Stroke::NONE, palette.disabled_text)
    } else {
        match role {
            ButtonRole::Primary => {
                let fill = if pressed {
                    palette.accent_pressed
                } else if hovered {
                    palette.accent_hover
                } else {
                    palette.accent
                };
                (fill, Stroke::NONE, palette.on_accent)
            }
            ButtonRole::Secondary => {
                let fill = if pressed {
                    palette.button_active
                } else if hovered {
                    palette.button_hover
                } else {
                    palette.button_bg
                };
                let stroke_color = if pressed || hovered {
                    palette.border_strong
                } else {
                    palette.button_border
                };
                (
                    fill,
                    Stroke::new(HAIRLINE_WIDTH, stroke_color),
                    palette.text,
                )
            }
        }
    };

    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), fill);
    if stroke != Stroke::NONE {
        painter.rect_stroke(
            rect,
            CornerRadius::same(RADIUS_CONTROL),
            stroke,
            StrokeKind::Inside,
        );
    }
    paint_centered_text(
        ui,
        rect,
        label,
        &ui_font(FONT_BUTTON),
        text_color,
        (rect.width() - 2.0 * BUTTON_PAD_X).max(0.0),
    );

    if enabled && response.has_focus() {
        paint_focus_ring(ui, rect, RADIUS_CONTROL, palette);
    }
    pointer_if_hovered(ui, &response, enabled);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, label));
    with_tooltip(response, tooltip)
}

/// Paints a field background, hosts a frameless `TextEdit`, then paints the
/// inline ghost suggestion, placeholder, `Tab` keycap, border and focus ring.
///
/// `candidate` is only invoked while the field is focused (or on the frame it
/// gains focus, so cached live context can refresh). It returns a full accepted
/// value plus the untyped suffix, and the widget enforces focus/caret rules,
/// Tab acceptance, Esc dismissal and suppression while the value is unchanged.
#[allow(clippy::too_many_arguments)]
pub fn text_field(
    ui: &mut Ui,
    rect: Rect,
    id: egui::Id,
    value: &mut String,
    hint: &str,
    palette: &Palette,
    completion: &mut FieldCompletionState,
    candidate: &mut dyn FnMut(&str, bool) -> Option<Suggestion>,
) -> Response {
    let hovered = ui.rect_contains_pointer(rect);
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        if hovered {
            palette.field_hover_bg
        } else {
            palette.field_bg
        },
    );

    let inner = rect.shrink(1.0);
    let field_id = id;

    // Drop state that no longer belongs to the current value.
    if completion.dismissed_value.as_deref() != Some(value.as_str()) {
        completion.dismissed_value = None;
    }
    let ghost_last = completion.ghost_visible
        && completion.shown_value == *value
        && completion
            .shown_candidate
            .as_deref()
            .is_some_and(|candidate| {
                candidate != value.as_str() && candidate.starts_with(value.as_str())
            });
    if !ghost_last {
        completion.ghost_visible = false;
        completion.shown_candidate = None;
    }

    let mut handled_key = false;
    let mut accepted_tab = false;
    if ghost_last {
        let focus_on_field = ui.memory(|memory| memory.has_focus(field_id));
        if focus_on_field && consume_plain_tab(ui) {
            if let Some(candidate) = completion.shown_candidate.clone() {
                *value = candidate.clone();
                completion.dismissed_value = Some(candidate);
                completion.ghost_visible = false;
                completion.shown_candidate = None;
                handled_key = true;
                accepted_tab = true;
            }
        } else {
            let escape_pressed = ui.input(|input| input.key_pressed(Key::Escape));
            let focus_cleared = ui.memory(|memory| memory.focused().is_none());
            if escape_pressed && (focus_on_field || focus_cleared) {
                consume_escape_events(ui);
                completion.dismissed_value = Some(value.clone());
                completion.ghost_visible = false;
                completion.shown_candidate = None;
                handled_key = true;
            }
        }
    }

    let key_font = FontId::monospace(FONT_SMALL);
    let keycap_size = keycap_size(ui, "Tab", &key_font);
    // The keycap sits inside the right padding. Subtracting its width from the
    // edit area keeps typed text and ghost text clear of it.
    let text_area = if completion.ghost_visible {
        let right = (inner.right() - keycap_size.x)
            .max(inner.left() + 24.0)
            .min(inner.right());
        Rect::from_min_max(inner.min, Pos2::new(right, inner.bottom()))
    } else {
        inner
    };
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(text_area)
            .id_salt(("us_text_field_ui", hint))
            .layout(Layout::centered_and_justified(Direction::TopDown)),
    );
    let output = TextEdit::singleline(value)
        .id(field_id)
        .frame(false)
        .desired_width(text_area.width())
        .min_size(text_area.size())
        .font(ui_font(FONT_UI))
        .text_color(palette.text)
        .vertical_align(Align::Center)
        .margin(Margin::symmetric(FIELD_PAD_X as i8, 0))
        .show(&mut child);
    let response = output.response;

    // Keep Esc with the app's layered Esc handling. egui otherwise clears the
    // focused widget on Esc, which strands focus after Esc cancels a search
    // even though the field that started it should remain the keyboard home.
    if response.has_focus() {
        ui.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                field_id,
                EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                    tab: false,
                },
            );
        });
    }

    let focused = response.has_focus();
    let gained_focus = focused && !completion.was_focused;
    if completion.dismissed_value.as_deref() != Some(value.as_str()) {
        completion.dismissed_value = None;
    }
    let mut ghost_to_paint: Option<String> = None;
    if !focused {
        if !handled_key && completion.was_focused {
            completion.dismissed_value = None;
        }
        completion.ghost_visible = false;
        completion.shown_candidate = None;
        completion.was_focused = false;
    } else {
        completion.was_focused = true;
        if handled_key {
            completion.ghost_visible = false;
            completion.shown_candidate = None;
        } else {
            let dismissed = completion.dismissed_value.as_deref() == Some(value.as_str());
            let at_end = output.cursor_range.is_some_and(|range| {
                range.is_empty() && range.primary.ccursor.index == value.chars().count()
            });
            let mut suggestion = None;
            if (!dismissed && at_end) || gained_focus {
                let computed = candidate(value, gained_focus);
                if !dismissed && at_end {
                    suggestion = computed;
                }
            }
            if let Some(suggestion) = suggestion {
                if !suggestion.ghost.is_empty()
                    && suggestion.accepted != *value
                    && suggestion.accepted.starts_with(value.as_str())
                {
                    ghost_to_paint = Some(suggestion.ghost);
                    completion.ghost_visible = true;
                    completion.shown_value = value.clone();
                    completion.shown_candidate = Some(suggestion.accepted);
                } else {
                    completion.ghost_visible = false;
                    completion.shown_candidate = None;
                }
            } else {
                completion.ghost_visible = false;
                completion.shown_candidate = None;
            }
        }
    }

    if handled_key {
        if accepted_tab {
            let mut state = TextEditState::load(ui.ctx(), field_id).unwrap_or_default();
            let end = egui::text::CCursor::new(value.chars().count());
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(end)));
            state.store(ui.ctx(), field_id);
        }
        // A plain Tab may have started egui's focus traversal before this
        // widget ran. Drain the pending "give to next" state and keep focus.
        let sink = field_id.with("us_completion_focus_sink");
        let layer_id = ui.layer_id();
        ui.memory_mut(|memory| {
            memory.interested_in_focus(sink, layer_id);
            memory.request_focus(field_id);
        });
    }

    let mut keycap_rect = None;
    if let Some(ghost) = ghost_to_paint.as_deref() {
        let keycap = Rect::from_center_size(
            Pos2::new(
                inner.right() - KEYCAP_RIGHT_PAD - keycap_size.x * 0.5,
                inner.center().y,
            ),
            keycap_size,
        );
        keycap_rect = Some(keycap);
        let right_limit = (keycap.left() - KEYCAP_GAP)
            .min(output.text_clip_rect.right())
            .min(inner.right());
        let start_x = output.galley_pos.x + output.galley.size().x;
        let max_width = right_limit - start_x;
        if max_width > 1.0 {
            let clip = Rect::from_min_max(
                Pos2::new(start_x.max(inner.left()), inner.top()),
                Pos2::new(right_limit, inner.bottom()),
            );
            if clip.width() > 0.0 {
                let ghost_galley =
                    truncated_galley(ui, ghost, &ui_font(FONT_UI), palette.muted, max_width);
                let painter = ui.painter().with_clip_rect(clip);
                painter.galley(
                    Pos2::new(start_x, output.galley_pos.y),
                    ghost_galley,
                    palette.muted,
                );
            }
        }
    }

    let placeholder_painted = value.is_empty() && ghost_to_paint.is_none();
    if placeholder_painted {
        let placeholder = truncated_galley(
            ui,
            hint,
            &ui_font(FONT_UI),
            palette.muted,
            (inner.width() - 2.0 * FIELD_PAD_X).max(0.0),
        );
        ui.painter().galley(
            Pos2::new(
                inner.left() + FIELD_PAD_X,
                inner.center().y - placeholder.size().y * 0.5,
            ),
            placeholder,
            palette.muted,
        );
    }

    if focused && (ghost_to_paint.is_some() || placeholder_painted) {
        if let Some(range) = output.cursor_range {
            let font = ui_font(FONT_UI);
            let row_height = ui.fonts(|fonts| fonts.row_height(&font));
            let cursor = egui::text_selection::text_cursor_state::cursor_rect(
                &output.galley,
                &range.primary,
                row_height,
            )
            .translate(output.galley_pos.to_vec2());
            let painter = ui
                .painter()
                .with_clip_rect(output.text_clip_rect.expand(1.0));
            egui::text_selection::visuals::paint_cursor_end(&painter, ui.visuals(), cursor);
        }
    }

    if let Some(keycap) = keycap_rect {
        paint_keycap(ui, keycap, "Tab", &key_font, palette.muted, palette);
    }

    let border = if response.has_focus() {
        Stroke::new(HAIRLINE_WIDTH, palette.accent)
    } else if response.hovered() {
        Stroke::new(HAIRLINE_WIDTH, palette.border_strong)
    } else {
        Stroke::new(HAIRLINE_WIDTH, palette.border)
    };
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        border,
        StrokeKind::Inside,
    );
    if response.has_focus() {
        paint_focus_ring(ui, rect, RADIUS_CONTROL, palette);
    }
    response
}

/// Fixed-width segmented mode switch: Text | Regex | Fuzzy.
pub fn segmented_control(
    ui: &mut Ui,
    rect: Rect,
    labels: [&str; 3],
    tooltips: [&str; 3],
    selected: usize,
    palette: &Palette,
) -> Option<usize> {
    ui.painter()
        .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), palette.field_bg);

    let inner = rect.shrink(2.0);
    let cell_width = ((inner.width() - 2.0 * SEGMENT_GAP) / 3.0).max(0.0);
    let mut clicked = None;
    let mut any_focus = false;
    let mut any_hover = false;

    for index in 0..3 {
        let left = inner.left() + index as f32 * (cell_width + SEGMENT_GAP);
        let cell = Rect::from_min_max(
            Pos2::new(left, inner.top()),
            Pos2::new(left + cell_width, inner.bottom()),
        );
        let response = ui.interact(cell, control_id(ui, "mode", index), Sense::click());
        let hovered = response.hovered();
        any_hover |= hovered;
        any_focus |= response.has_focus();

        let is_selected = index == selected;
        let fill = if is_selected {
            if hovered {
                palette.accent_soft_hover
            } else {
                palette.accent_soft
            }
        } else if hovered {
            palette.button_hover
        } else {
            Color32::TRANSPARENT
        };
        if fill != Color32::TRANSPARENT {
            ui.painter()
                .rect_filled(cell, CornerRadius::same(RADIUS_CHIP), fill);
        }
        let text_color = if is_selected {
            palette.accent
        } else if hovered {
            palette.text
        } else {
            palette.muted
        };
        paint_centered_text(
            ui,
            cell,
            labels[index],
            &ui_font(FONT_BUTTON),
            text_color,
            cell.width() - 4.0,
        );

        pointer_if_hovered(ui, &response, true);
        let response = with_tooltip(response, Some(tooltips[index]));
        if activated(ui, &response) {
            clicked = Some(index);
        }
        response.widget_info(|| {
            WidgetInfo::selected(
                WidgetType::RadioButton,
                true,
                index == selected,
                labels[index],
            )
        });
    }

    let border = if any_focus {
        palette.accent
    } else if any_hover {
        palette.border_strong
    } else {
        palette.border
    };
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        Stroke::new(HAIRLINE_WIDTH, border),
        StrokeKind::Inside,
    );
    if any_focus {
        paint_focus_ring(ui, rect, RADIUS_CONTROL, palette);
    }
    clicked
}

pub fn chip_width(ui: &Ui, label: &str) -> f32 {
    let text = layout_text(ui, label, &ui_font(FONT_BUTTON), Color32::WHITE);
    CHIP_PAD_X * 2.0 + CHIP_ICON_SLOT + CHIP_ICON_GAP + text.size().x
}

/// A compact toggle chip. The check-mark slot is reserved even when unselected,
/// so toggling never changes the chip's width or moves its neighbours.
pub fn toggle_chip(
    ui: &mut Ui,
    rect: Rect,
    label: &str,
    selected: bool,
    enabled: bool,
    palette: &Palette,
    tooltip: Option<&str>,
) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.interact(rect, control_id(ui, "chip", label), sense);
    let hovered = enabled && response.hovered();
    let pressed = enabled && response.is_pointer_button_down_on();

    let (fill, stroke_color, text_color) = if !enabled {
        (palette.disabled_bg, palette.border, palette.disabled_text)
    } else if selected {
        (
            if hovered {
                palette.accent_soft_hover
            } else {
                palette.accent_soft
            },
            palette.accent,
            palette.accent,
        )
    } else {
        (
            if pressed {
                palette.button_active
            } else if hovered {
                palette.button_hover
            } else {
                palette.button_bg
            },
            if hovered {
                palette.border_strong
            } else {
                palette.button_border
            },
            palette.text,
        )
    };

    ui.painter()
        .rect_filled(rect, CornerRadius::same(RADIUS_CHIP), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CHIP),
        Stroke::new(HAIRLINE_WIDTH, stroke_color),
        StrokeKind::Inside,
    );

    let center_y = rect.center().y;
    if selected && enabled {
        let check_rect = Rect::from_min_size(
            Pos2::new(rect.left() + CHIP_PAD_X, center_y - CHECK_SIZE * 0.5),
            Vec2::splat(CHECK_SIZE),
        );
        paint_check(ui, check_rect, palette.accent);
    }

    let text_left = rect.left() + CHIP_PAD_X + CHIP_ICON_SLOT + CHIP_ICON_GAP;
    let text = layout_text(ui, label, &ui_font(FONT_BUTTON), text_color);
    let text_pos = Pos2::new(text_left, center_y - text.size().y * 0.5);
    ui.painter().galley(text_pos, text, text_color);

    if enabled && response.has_focus() {
        paint_focus_ring(ui, rect, RADIUS_CHIP, palette);
    }
    pointer_if_hovered(ui, &response, enabled);
    response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, selected, label));
    with_tooltip(response, tooltip)
}

fn paint_check(ui: &Ui, rect: Rect, color: Color32) {
    let stroke = Stroke::new(1.6_f32, color);
    let a = Pos2::new(rect.left() + 1.5, rect.center().y + 0.5);
    let b = Pos2::new(rect.left() + 4.0, rect.bottom() - 1.5);
    let c = Pos2::new(rect.right() - 0.5, rect.top() + 1.5);
    ui.painter().line_segment([a, b], stroke);
    ui.painter().line_segment([b, c], stroke);
}

/// A compact disclosure chevron for foldable rows. `expanded` points down;
/// a folded row points right.
pub fn disclosure_chevron(ui: &Ui, center: Pos2, expanded: bool, color: Color32) {
    let stroke = Stroke::new(1.5_f32, color);
    let (a, tip, b) = if expanded {
        (
            Pos2::new(center.x - CHEVRON_HALF, center.y - 2.0),
            Pos2::new(center.x, center.y + 2.0),
            Pos2::new(center.x + CHEVRON_HALF, center.y - 2.0),
        )
    } else {
        (
            Pos2::new(center.x - 2.0, center.y - CHEVRON_HALF),
            Pos2::new(center.x + 2.0, center.y),
            Pos2::new(center.x - 2.0, center.y + CHEVRON_HALF),
        )
    };
    ui.painter().line_segment([a, tip], stroke);
    ui.painter().line_segment([tip, b], stroke);
}

/// The Filters disclosure trigger. It has a fixed width and carries a count badge.
pub fn filters_button(
    ui: &mut Ui,
    rect: Rect,
    count: usize,
    expanded: bool,
    palette: &Palette,
    tooltip: Option<&str>,
) -> Response {
    let response = ui.interact(rect, control_id(ui, "filters", 0), Sense::click());
    let hovered = response.hovered();
    let pressed = response.is_pointer_button_down_on();
    let (fill, stroke, text_color) = if expanded {
        (
            if hovered {
                palette.accent_soft_hover
            } else {
                palette.accent_soft
            },
            palette.accent,
            palette.accent,
        )
    } else {
        (
            if pressed {
                palette.button_active
            } else if hovered {
                palette.button_hover
            } else {
                palette.button_bg
            },
            if hovered {
                palette.border_strong
            } else {
                palette.button_border
            },
            palette.text,
        )
    };

    ui.painter()
        .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), fill);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        Stroke::new(HAIRLINE_WIDTH, stroke),
        StrokeKind::Inside,
    );

    let center_y = rect.center().y;
    let label_font = ui_font(FONT_BUTTON);
    let label_galley = layout_text(ui, "Filters", &label_font, text_color);
    let label_pos = Pos2::new(
        rect.left() + BUTTON_PAD_X,
        center_y - label_galley.size().y * 0.5,
    );
    ui.painter()
        .galley(label_pos, label_galley.clone(), text_color);
    let x = label_pos.x + label_galley.size().x + SPACE_1;

    let count_text = count.to_string();
    let count_galley = layout_text(ui, &count_text, &ui_font(FONT_SMALL), text_color);
    let badge_width = (count_galley.size().x + 8.0).max(16.0);
    let badge_rect = Rect::from_center_size(
        Pos2::new(x + badge_width * 0.5, center_y),
        Vec2::new(badge_width, 16.0),
    );
    let (badge_fill, badge_text) = if count == 0 {
        (
            Color32::TRANSPARENT,
            if expanded { text_color } else { palette.muted },
        )
    } else if expanded {
        (palette.accent, palette.on_accent)
    } else {
        (palette.accent_soft, palette.accent)
    };
    if badge_fill != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(badge_rect, CornerRadius::same(8), badge_fill);
    }
    ui.painter().text(
        badge_rect.center(),
        Align2::CENTER_CENTER,
        count_text,
        ui_font(FONT_SMALL),
        badge_text,
    );

    let chevron_center = Pos2::new(rect.right() - 12.0, center_y);
    let dir = if expanded { -1.0 } else { 1.0 };
    let stroke = Stroke::new(1.5_f32, text_color);
    ui.painter().line_segment(
        [
            Pos2::new(
                chevron_center.x - CHEVRON_HALF,
                chevron_center.y - dir * 2.0,
            ),
            Pos2::new(chevron_center.x, chevron_center.y + dir * 2.0),
        ],
        stroke,
    );
    ui.painter().line_segment(
        [
            Pos2::new(chevron_center.x, chevron_center.y + dir * 2.0),
            Pos2::new(
                chevron_center.x + CHEVRON_HALF,
                chevron_center.y - dir * 2.0,
            ),
        ],
        stroke,
    );

    if response.has_focus() {
        paint_focus_ring(ui, rect, RADIUS_CONTROL, palette);
    }
    pointer_if_hovered(ui, &response, true);
    response.widget_info(|| {
        WidgetInfo::labeled(WidgetType::Button, true, format!("Filters ({count})"))
    });
    with_tooltip(response, tooltip)
}

/// Context stepper: minus button, editable drag value, plus button.
pub fn context_stepper(ui: &mut Ui, rect: Rect, value: &mut usize, palette: &Palette) {
    ui.painter()
        .rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), palette.field_bg);

    let button_width = 26.0;
    let minus_rect = Rect::from_min_max(
        Pos2::new(rect.left(), rect.top()),
        Pos2::new(rect.left() + button_width, rect.bottom()),
    );
    let plus_rect = Rect::from_min_max(
        Pos2::new(rect.right() - button_width, rect.top()),
        Pos2::new(rect.right(), rect.bottom()),
    );
    let value_rect = Rect::from_min_max(
        Pos2::new(minus_rect.right(), rect.top()),
        Pos2::new(plus_rect.left(), rect.bottom()),
    );

    let minus_enabled = *value > 0;
    let plus_enabled = *value < 50;
    let minus_resp = ui.interact(
        minus_rect,
        control_id(ui, "context", "minus"),
        if minus_enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let plus_resp = ui.interact(
        plus_rect,
        control_id(ui, "context", "plus"),
        if plus_enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    if minus_enabled && activated(ui, &minus_resp) {
        *value = value.saturating_sub(1);
    }
    if plus_enabled && activated(ui, &plus_resp) {
        *value = (*value + 1).min(50);
    }

    paint_step_zone(ui, minus_rect, &minus_resp, minus_enabled, true, palette);
    paint_step_zone(ui, plus_rect, &plus_resp, plus_enabled, false, palette);

    let dv_response = {
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(value_rect)
                .layout(Layout::centered_and_justified(Direction::TopDown)),
        );
        child
            .scope(|ui| {
                let visuals = &mut ui.style_mut().visuals;
                visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
                visuals.widgets.hovered.weak_bg_fill = palette.button_hover;
                visuals.widgets.active.weak_bg_fill = palette.button_active;
                visuals.widgets.inactive.bg_stroke = Stroke::NONE;
                visuals.widgets.hovered.bg_stroke = Stroke::NONE;
                visuals.widgets.active.bg_stroke = Stroke::NONE;
                visuals.widgets.inactive.fg_stroke =
                    Stroke::new(HAIRLINE_WIDTH, palette.text_strong);
                visuals.widgets.hovered.fg_stroke =
                    Stroke::new(HAIRLINE_WIDTH, palette.text_strong);
                visuals.widgets.active.fg_stroke = Stroke::new(HAIRLINE_WIDTH, palette.text_strong);
                for widget in [
                    &mut visuals.widgets.inactive,
                    &mut visuals.widgets.hovered,
                    &mut visuals.widgets.active,
                ] {
                    widget.corner_radius = CornerRadius::same(RADIUS_CHIP);
                }
                visuals.extreme_bg_color = palette.field_bg;
                ui.style_mut().spacing.button_padding = Vec2::new(4.0, 2.0);
                ui.style_mut().spacing.interact_size = Vec2::new(value_rect.width(), CHIP_HEIGHT);
                ui.add(
                    DragValue::new(value)
                        .range(0..=50)
                        .speed(1.0)
                        .fixed_decimals(0),
                )
            })
            .inner
    };

    let minus_hover = minus_resp.hovered();
    let plus_hover = plus_resp.hovered();
    let any_focus = minus_resp.has_focus() || plus_resp.has_focus() || dv_response.has_focus();
    let ring_hover = minus_hover || plus_hover || dv_response.hovered();
    let border_color = if any_focus {
        palette.accent
    } else if ring_hover {
        palette.border_strong
    } else {
        palette.border
    };
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(RADIUS_CONTROL),
        Stroke::new(HAIRLINE_WIDTH, border_color),
        StrokeKind::Inside,
    );
    if any_focus {
        paint_focus_ring(ui, rect, RADIUS_CONTROL, palette);
    }

    pointer_if_hovered(ui, &minus_resp, minus_enabled);
    pointer_if_hovered(ui, &plus_resp, plus_enabled);
    let minus_resp = with_tooltip(
        minus_resp,
        minus_enabled.then_some("Decrease context lines"),
    );
    let plus_resp = with_tooltip(plus_resp, plus_enabled.then_some("Increase context lines"));
    minus_resp.widget_info(|| {
        WidgetInfo::labeled(WidgetType::Button, minus_enabled, "Decrease context lines")
    });
    plus_resp.widget_info(|| {
        WidgetInfo::labeled(WidgetType::Button, plus_enabled, "Increase context lines")
    });
}

fn paint_step_zone(
    ui: &Ui,
    rect: Rect,
    response: &Response,
    enabled: bool,
    minus: bool,
    palette: &Palette,
) {
    let hovered = enabled && response.hovered();
    let pressed = enabled && response.is_pointer_button_down_on();
    if hovered || pressed {
        let fill = if pressed {
            palette.button_active
        } else {
            palette.button_hover
        };
        ui.painter().rect_filled(
            rect.shrink2(Vec2::new(2.0, 2.0)),
            CornerRadius::same(RADIUS_CHIP),
            fill,
        );
    }
    let color = if enabled {
        palette.muted
    } else {
        palette.disabled_text
    };
    let center = rect.center();
    let half = 4.0;
    let stroke = Stroke::new(1.5_f32, color);
    ui.painter().line_segment(
        [
            Pos2::new(center.x - half, center.y),
            Pos2::new(center.x + half, center.y),
        ],
        stroke,
    );
    if !minus {
        ui.painter().line_segment(
            [
                Pos2::new(center.x, center.y - half),
                Pos2::new(center.x, center.y + half),
            ],
            stroke,
        );
    }
}

/// A quiet keycap + action pair used by the empty state.
pub fn key_hint_row(
    ui: &Ui,
    center_x: f32,
    center_y: f32,
    hints: &[(&str, &str)],
    palette: &Palette,
) {
    let key_font = FontId::monospace(FONT_SMALL);
    let label_font = ui_font(FONT_SMALL);
    let mut pair_widths = Vec::with_capacity(hints.len());
    let mut total = 0.0;
    for (index, (key, action)) in hints.iter().enumerate() {
        let cap = layout_text(ui, key, &key_font, palette.muted);
        let label = layout_text(ui, action, &label_font, palette.muted);
        let width = cap.size().x + 2.0 * KEY_CAP_PAD_X + KEY_HINT_GAP + label.size().x;
        pair_widths.push((width, cap.size().x, label.size().x));
        total += width;
        if index + 1 < hints.len() {
            total += KEY_PAIR_GAP;
        }
    }

    let mut x = center_x - total * 0.5;
    for (index, (key, action)) in hints.iter().enumerate() {
        let (pair_width, key_width, _) = pair_widths[index];
        let cap_width = key_width + 2.0 * KEY_CAP_PAD_X;
        let cap_rect = Rect::from_center_size(
            Pos2::new(x + cap_width * 0.5, center_y),
            Vec2::new(cap_width, KEY_CAP_HEIGHT),
        );
        paint_keycap(ui, cap_rect, key, &key_font, palette.text, palette);
        ui.painter().text(
            Pos2::new(x + cap_width + KEY_HINT_GAP, center_y),
            Align2::LEFT_CENTER,
            action,
            label_font.clone(),
            palette.muted,
        );
        x += pair_width + KEY_PAIR_GAP;
    }
}

/// Paints a rotating progress arc at the current egui time. Unlike
/// [`egui::Spinner`], this never requests a repaint itself: the caller's
/// `request_repaint_after` tick drives the animation, while user input and
/// worker wakeups can still trigger an earlier frame.
pub fn paint_progress_indicator(ui: &Ui, rect: Rect, color: Color32) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let radius = (rect.height() / 2.0) - 2.0;
    let n_points = 20;
    let time = ui.input(|input| input.time);
    let start_angle = time * std::f64::consts::TAU;
    let end_angle = start_angle + 240f64.to_radians() * time.sin();
    let points: Vec<Pos2> = (0..n_points)
        .map(|i| {
            let t = i as f64 / n_points as f64;
            let angle = start_angle + (end_angle - start_angle) * t;
            let (sin, cos) = angle.sin_cos();
            rect.center() + radius * Vec2::new(cos as f32, sin as f32)
        })
        .collect();
    ui.painter()
        .add(egui::Shape::line(points, Stroke::new(3.0_f32, color)));
}

/// Allocates a fixed-size progress indicator and reports it as a progress
/// widget for accessibility. It relies on the caller scheduling repaints.
pub fn progress_indicator(ui: &mut Ui, size: f32, color: Color32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    response.widget_info(|| WidgetInfo::new(WidgetType::ProgressIndicator));
    paint_progress_indicator(ui, rect, color);
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Modifiers, RawInput};

    fn key_event(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn run_frame(
        ctx: &egui::Context,
        value: &mut String,
        completion: &mut FieldCompletionState,
        palette: &Palette,
        events: Vec<Event>,
        request_focus: bool,
    ) -> bool {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 100.0))),
            events,
            ..Default::default()
        };
        let mut focused = false;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let rect = Rect::from_min_size(
                    Pos2::new(10.0, 10.0),
                    Vec2::new(300.0, crate::theme::CONTROL_HEIGHT),
                );
                let response = text_field(
                    ui,
                    rect,
                    text_field_id("test"),
                    value,
                    "Test field",
                    palette,
                    completion,
                    &mut |current, _gained| {
                        let rest = "foobar".strip_prefix(current)?;
                        (!rest.is_empty()).then(|| Suggestion {
                            accepted: "foobar".to_owned(),
                            ghost: rest.to_owned(),
                        })
                    },
                );
                if request_focus {
                    response.request_focus();
                }
                focused = response.has_focus();
            });
        });
        focused
    }

    fn show_ghost_for_foo(ctx: &egui::Context) -> (String, FieldCompletionState, Palette) {
        let palette = Palette::for_dark(false);
        let mut value = "foo".to_owned();
        let mut completion = FieldCompletionState::default();
        assert!(run_frame(
            ctx,
            &mut value,
            &mut completion,
            &palette,
            Vec::new(),
            true
        ));
        run_frame(
            ctx,
            &mut value,
            &mut completion,
            &palette,
            Vec::new(),
            false,
        );
        assert!(completion.ghost_visible);
        assert_eq!(completion.shown_candidate.as_deref(), Some("foobar"));
        (value, completion, palette)
    }

    #[test]
    fn tab_accepts_ghost_then_next_tab_moves_focus() {
        let ctx = egui::Context::default();
        let palette = Palette::for_dark(false);
        let mut value = String::new();
        let mut completion = FieldCompletionState::default();
        assert!(run_frame(
            &ctx,
            &mut value,
            &mut completion,
            &palette,
            Vec::new(),
            true
        ));
        run_frame(
            &ctx,
            &mut value,
            &mut completion,
            &palette,
            Vec::new(),
            false,
        );
        assert!(completion.ghost_visible);
        assert_eq!(completion.shown_candidate.as_deref(), Some("foobar"));

        let focused = run_frame(
            &ctx,
            &mut value,
            &mut completion,
            &palette,
            vec![key_event(Key::Tab, Modifiers::NONE)],
            false,
        );
        assert_eq!(value, "foobar");
        assert!(focused);
        assert!(!completion.ghost_visible);
        assert_eq!(completion.dismissed_value.as_deref(), Some("foobar"));

        let focused = run_frame(
            &ctx,
            &mut value,
            &mut completion,
            &palette,
            vec![key_event(Key::Tab, Modifiers::NONE)],
            false,
        );
        assert_eq!(value, "foobar");
        assert!(!focused);
    }

    #[test]
    fn shift_tab_never_accepts_the_ghost() {
        let ctx = egui::Context::default();
        let (mut value, mut completion, palette) = show_ghost_for_foo(&ctx);
        run_frame(
            &ctx,
            &mut value,
            &mut completion,
            &palette,
            vec![key_event(Key::Tab, Modifiers::SHIFT)],
            false,
        );
        assert_eq!(value, "foo");
        assert!(completion.dismissed_value.is_none());
    }

    #[test]
    fn escape_dismisses_ghost_and_suppresses_until_the_value_changes() {
        let ctx = egui::Context::default();
        let (mut value, mut completion, palette) = show_ghost_for_foo(&ctx);
        let focused = run_frame(
            &ctx,
            &mut value,
            &mut completion,
            &palette,
            vec![key_event(Key::Escape, Modifiers::NONE)],
            false,
        );
        assert_eq!(value, "foo");
        assert!(focused);
        assert!(!completion.ghost_visible);
        assert_eq!(completion.dismissed_value.as_deref(), Some("foo"));

        run_frame(
            &ctx,
            &mut value,
            &mut completion,
            &palette,
            Vec::new(),
            false,
        );
        assert!(!completion.ghost_visible);
        assert_eq!(completion.dismissed_value.as_deref(), Some("foo"));

        value = "fo".to_owned();
        run_frame(
            &ctx,
            &mut value,
            &mut completion,
            &palette,
            Vec::new(),
            false,
        );
        assert!(completion.ghost_visible);
        assert!(completion.dismissed_value.is_none());
    }

    #[test]
    fn enter_does_not_accept_and_caret_movement_hides_the_ghost() {
        let ctx = egui::Context::default();
        let (mut value, mut completion, palette) = show_ghost_for_foo(&ctx);
        run_frame(
            &ctx,
            &mut value,
            &mut completion,
            &palette,
            vec![key_event(Key::ArrowLeft, Modifiers::NONE)],
            false,
        );
        assert_eq!(value, "foo");
        assert!(!completion.ghost_visible);

        let enter_ctx = egui::Context::default();
        let (mut value, mut completion, palette) = show_ghost_for_foo(&enter_ctx);
        run_frame(
            &enter_ctx,
            &mut value,
            &mut completion,
            &palette,
            vec![key_event(Key::Enter, Modifiers::NONE)],
            false,
        );
        assert_eq!(value, "foo");
        assert!(!completion.ghost_visible);
    }

    #[test]
    fn escape_keeps_focus_in_the_field_for_the_app_layers() {
        let ctx = egui::Context::default();
        let palette = Palette::for_dark(false);
        let mut value = String::new();
        let mut completion = FieldCompletionState::default();
        assert!(run_frame(
            &ctx,
            &mut value,
            &mut completion,
            &palette,
            Vec::new(),
            true
        ));
        run_frame(
            &ctx,
            &mut value,
            &mut completion,
            &palette,
            Vec::new(),
            false,
        );
        let focused = run_frame(
            &ctx,
            &mut value,
            &mut completion,
            &palette,
            vec![key_event(Key::Escape, Modifiers::NONE)],
            false,
        );
        assert!(
            focused,
            "Esc must reach the app's layered handling without dropping field focus"
        );
    }
}

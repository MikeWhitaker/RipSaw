use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{
    self, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Shadow,
    Stroke, TextStyle, Theme, ThemePreference, Visuals,
};

use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

/// Spacing scale: every gap and padding is one of these four steps.
pub const SPACE_1: f32 = 4.0;
pub const SPACE_2: f32 = 8.0;
pub const SPACE_3: f32 = 12.0;
pub const SPACE_4: f32 = 16.0;

/// Control and layout heights.
pub const CONTROL_HEIGHT: f32 = 28.0;
pub const CHIP_HEIGHT: f32 = 24.0;
pub const SUMMARY_HEIGHT: f32 = 32.0;
pub const KEY_CAP_HEIGHT: f32 = 20.0;

/// Corner radii.
pub const RADIUS_CONTROL: u8 = 6;
pub const RADIUS_CONTAINER: u8 = 8;
pub const RADIUS_CHIP: u8 = 4;
pub const RADIUS_ROW: u8 = 4;
pub const RADIUS_BAR: u8 = 1;

/// Type sizes, all in Segoe UI / Consolas.
pub const FONT_UI: f32 = 13.0;
pub const FONT_SMALL: f32 = 11.5;
pub const FONT_BUTTON: f32 = 12.5;
pub const FONT_SUMMARY: f32 = 12.5;
pub const FONT_CODE: f32 = 12.5;
pub const FONT_HEADER: f32 = 13.0;
pub const FONT_TITLE: f32 = 15.0;

/// Shared metric inside custom controls.
pub const BUTTON_PAD_X: f32 = 10.0;
pub const FIELD_PAD_X: f32 = 10.0;
pub const CHIP_PAD_X: f32 = 8.0;
pub const CHIP_ICON_SLOT: f32 = 10.0;
pub const CHIP_ICON_GAP: f32 = 4.0;
pub const FOCUS_RING_EXPAND: f32 = 2.0;
pub const FOCUS_RING_WIDTH: f32 = 1.5;
pub const HAIRLINE_WIDTH: f32 = 1.0;

/// Foreground/background pair for a file-type accent (icon tile or type chip).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeTone {
    pub fg: Color32,
    pub bg: Color32,
}

/// Semantic accents for the Browse table's file categories.
///
/// These are deliberately separate from the success/warning/danger palette:
/// colour here classifies content, it does not communicate state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileTypeColors {
    pub folder: TypeTone,
    pub code: TypeTone,
    pub document: TypeTone,
    pub image: TypeTone,
    pub media: TypeTone,
    pub archive: TypeTone,
    pub data: TypeTone,
    pub executable: TypeTone,
    pub other: TypeTone,
}

impl FileTypeColors {
    pub fn for_dark(dark: bool) -> FileTypeColors {
        if dark {
            FileTypeColors {
                folder: TypeTone::new(0xed, 0xb4, 0x4f, 0x3a, 0x2e, 0x18),
                code: TypeTone::new(0x6c, 0xb6, 0xff, 0x1e, 0x30, 0x48),
                document: TypeTone::new(0xc7, 0xa6, 0xff, 0x32, 0x26, 0x4a),
                image: TypeTone::new(0xff, 0x8f, 0xb8, 0x45, 0x24, 0x3a),
                media: TypeTone::new(0x62, 0xd4, 0x9a, 0x17, 0x3b, 0x2a),
                archive: TypeTone::new(0xff, 0x9f, 0x5a, 0x48, 0x2b, 0x18),
                data: TypeTone::new(0x4f, 0xd6, 0xc4, 0x17, 0x3a, 0x38),
                executable: TypeTone::new(0xff, 0x7b, 0x72, 0x4a, 0x1f, 0x22),
                other: TypeTone::new(0xaa, 0xb4, 0xc0, 0x2b, 0x33, 0x3d),
            }
        } else {
            FileTypeColors {
                folder: TypeTone::new(0x8a, 0x52, 0x00, 0xff, 0xf0, 0xd6),
                code: TypeTone::new(0x05, 0x50, 0xae, 0xdc, 0xeb, 0xfc),
                document: TypeTone::new(0x66, 0x39, 0xba, 0xf0, 0xe8, 0xff),
                image: TypeTone::new(0xa1, 0x2a, 0x74, 0xff, 0xe3, 0xf1),
                media: TypeTone::new(0x11, 0x63, 0x29, 0xda, 0xfb, 0xe1),
                archive: TypeTone::new(0x95, 0x38, 0x00, 0xff, 0xe8, 0xd5),
                data: TypeTone::new(0x0b, 0x62, 0x5b, 0xd7, 0xf4, 0xf0),
                executable: TypeTone::new(0xa4, 0x0e, 0x26, 0xff, 0xe1, 0xe1),
                other: TypeTone::new(0x4d, 0x56, 0x5f, 0xee, 0xf1, 0xf4),
            }
        }
    }
}

impl TypeTone {
    const fn new(fg_r: u8, fg_g: u8, fg_b: u8, bg_r: u8, bg_g: u8, bg_b: u8) -> TypeTone {
        TypeTone {
            fg: Color32::from_rgb(fg_r, fg_g, fg_b),
            bg: Color32::from_rgb(bg_r, bg_g, bg_b),
        }
    }
}

/// Colours shared by egui widgets, custom controls, and the painted result rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub dark: bool,
    /// Calm canvas behind the results pane.
    pub app_bg: Color32,
    /// Raised surface behind the control panel.
    pub panel_bg: Color32,
    pub field_bg: Color32,
    pub field_hover_bg: Color32,
    pub text: Color32,
    pub text_strong: Color32,
    pub muted: Color32,
    pub disabled_text: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_pressed: Color32,
    pub on_accent: Color32,
    pub accent_soft: Color32,
    pub accent_soft_hover: Color32,
    pub focus_ring: Color32,
    pub hover_bg: Color32,
    pub selected_bg: Color32,
    pub match_bg: Color32,
    pub match_fg: Color32,
    pub danger: Color32,
    pub danger_bg: Color32,
    pub warning: Color32,
    pub warning_bg: Color32,
    pub notice_bg: Color32,
    pub header_file: Color32,
    pub header_dir: Color32,
    pub context_text: Color32,
    pub gutter: Color32,
    pub gap: Color32,
    pub button_bg: Color32,
    pub button_hover: Color32,
    pub button_active: Color32,
    pub button_border: Color32,
    pub disabled_bg: Color32,
    /// Category accents used by the Browse file list.
    pub file_types: FileTypeColors,
}

impl Palette {
    pub fn for_dark(dark: bool) -> Palette {
        if dark {
            Palette {
                dark,
                app_bg: Color32::from_rgb(0x1b, 0x1d, 0x20),
                panel_bg: Color32::from_rgb(0x21, 0x24, 0x28),
                field_bg: Color32::from_rgb(0x2a, 0x2e, 0x34),
                field_hover_bg: Color32::from_rgb(0x30, 0x35, 0x3c),
                text: Color32::from_rgb(0xe8, 0xea, 0xed),
                text_strong: Color32::from_rgb(0xf4, 0xf6, 0xf8),
                muted: Color32::from_rgb(0x9a, 0xa3, 0xad),
                disabled_text: Color32::from_rgb(0x83, 0x90, 0x9d),
                border: Color32::from_rgb(0x34, 0x3a, 0x42),
                border_strong: Color32::from_rgb(0x4a, 0x55, 0x62),
                accent: Color32::from_rgb(0x5a, 0xa9, 0xf5),
                accent_hover: Color32::from_rgb(0x79, 0xbc, 0xfb),
                accent_pressed: Color32::from_rgb(0x4a, 0x95, 0xdd),
                on_accent: Color32::from_rgb(0x0d, 0x17, 0x22),
                accent_soft: Color32::from_rgb(0x20, 0x36, 0x4d),
                accent_soft_hover: Color32::from_rgb(0x24, 0x3b, 0x55),
                focus_ring: Color32::from_rgb(0x7c, 0xc0, 0xff),
                hover_bg: Color32::from_rgb(0x25, 0x2a, 0x30),
                selected_bg: Color32::from_rgb(0x24, 0x38, 0x4f),
                match_bg: Color32::from_rgb(0x36, 0x5f, 0x8f),
                match_fg: Color32::from_rgb(0xff, 0xff, 0xff),
                danger: Color32::from_rgb(0xff, 0x81, 0x7a),
                danger_bg: Color32::from_rgb(0x38, 0x23, 0x27),
                warning: Color32::from_rgb(0xe3, 0xb3, 0x41),
                warning_bg: Color32::from_rgb(0x2e, 0x2a, 0x1e),
                notice_bg: Color32::from_rgb(0x23, 0x2c, 0x38),
                header_file: Color32::from_rgb(0xf0, 0xf2, 0xf4),
                header_dir: Color32::from_rgb(0x8d, 0x98, 0xa5),
                context_text: Color32::from_rgb(0xb6, 0xbe, 0xc8),
                gutter: Color32::from_rgb(0x7d, 0x89, 0x96),
                gap: Color32::from_rgb(0x7d, 0x89, 0x96),
                button_bg: Color32::from_rgb(0x2a, 0x2e, 0x34),
                button_hover: Color32::from_rgb(0x32, 0x38, 0x40),
                button_active: Color32::from_rgb(0x3a, 0x41, 0x4a),
                button_border: Color32::from_rgb(0x3f, 0x47, 0x52),
                disabled_bg: Color32::from_rgb(0x24, 0x28, 0x2d),
                file_types: FileTypeColors::for_dark(true),
            }
        } else {
            Palette {
                dark,
                app_bg: Color32::from_rgb(0xf4, 0xf5, 0xf7),
                panel_bg: Color32::from_rgb(0xff, 0xff, 0xff),
                field_bg: Color32::from_rgb(0xff, 0xff, 0xff),
                field_hover_bg: Color32::from_rgb(0xf8, 0xfa, 0xfc),
                text: Color32::from_rgb(0x1d, 0x21, 0x26),
                text_strong: Color32::from_rgb(0x11, 0x16, 0x1b),
                muted: Color32::from_rgb(0x5f, 0x6b, 0x78),
                disabled_text: Color32::from_rgb(0x64, 0x70, 0x7d),
                border: Color32::from_rgb(0xd5, 0xda, 0xe0),
                border_strong: Color32::from_rgb(0xb0, 0xbb, 0xc7),
                accent: Color32::from_rgb(0x0b, 0x66, 0xc3),
                accent_hover: Color32::from_rgb(0x09, 0x59, 0xad),
                accent_pressed: Color32::from_rgb(0x08, 0x4c, 0x93),
                on_accent: Color32::from_rgb(0xff, 0xff, 0xff),
                accent_soft: Color32::from_rgb(0xe7, 0xf1, 0xfd),
                accent_soft_hover: Color32::from_rgb(0xd8, 0xe8, 0xfb),
                focus_ring: Color32::from_rgb(0x0b, 0x66, 0xc3),
                hover_bg: Color32::from_rgb(0xee, 0xf2, 0xf6),
                selected_bg: Color32::from_rgb(0xe2, 0xed, 0xfb),
                match_bg: Color32::from_rgb(0xb7, 0xd8, 0xff),
                match_fg: Color32::from_rgb(0x14, 0x20, 0x2e),
                danger: Color32::from_rgb(0xb4, 0x23, 0x2d),
                danger_bg: Color32::from_rgb(0xfd, 0xec, 0xec),
                warning: Color32::from_rgb(0x7a, 0x52, 0x00),
                warning_bg: Color32::from_rgb(0xff, 0xf6, 0xe0),
                notice_bg: Color32::from_rgb(0xed, 0xf4, 0xfc),
                header_file: Color32::from_rgb(0x11, 0x16, 0x1b),
                header_dir: Color32::from_rgb(0x5f, 0x6b, 0x78),
                context_text: Color32::from_rgb(0x4f, 0x5b, 0x68),
                gutter: Color32::from_rgb(0x64, 0x70, 0x7d),
                gap: Color32::from_rgb(0x64, 0x70, 0x7d),
                button_bg: Color32::from_rgb(0xff, 0xff, 0xff),
                button_hover: Color32::from_rgb(0xf1, 0xf4, 0xf7),
                button_active: Color32::from_rgb(0xe7, 0xeb, 0xf0),
                button_border: Color32::from_rgb(0xd5, 0xda, 0xe0),
                disabled_bg: Color32::from_rgb(0xf1, 0xf3, 0xf5),
                file_types: FileTypeColors::for_dark(false),
            }
        }
    }
}

/// Read the Windows "app mode" preference. This is only a first-frame seed;
/// egui's System theme preference handles changes while the app is open.
pub fn windows_is_dark() -> bool {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .ok()
        .and_then(|key| key.get_value::<u32, _>("AppsUseLightTheme").ok())
        .map(|value| value == 0)
        .unwrap_or(false)
}

pub fn configure(ctx: &Context) {
    install_fonts(ctx);
    apply_builtin_styles(ctx);
}

/// Install the style rules shared by both built-in themes: spacing, text
/// styles, and the visuals derived from the built-in light/dark palettes.
pub fn apply_builtin_styles(ctx: &Context) {
    for theme in [Theme::Light, Theme::Dark] {
        let palette = Palette::for_dark(theme == Theme::Dark);
        ctx.style_mut_of(theme, |style| {
            style.visuals = make_visuals(&palette);
            style.spacing.item_spacing = egui::vec2(SPACE_2, SPACE_2);
            style.spacing.button_padding = egui::vec2(SPACE_2, SPACE_1);
            style.spacing.interact_size = egui::vec2(CONTROL_HEIGHT, CONTROL_HEIGHT);
            style.spacing.scroll.floating = true;
            style.spacing.scroll.bar_width = 8.0;
            style.spacing.scroll.floating_width = 4.0;
            style.spacing.scroll.floating_allocated_width = 0.0;
            style.spacing.scroll.foreground_color = false;
            style.spacing.scroll.dormant_background_opacity = 0.0;
            style.spacing.scroll.dormant_handle_opacity = 0.0;
            style.spacing.scroll.active_background_opacity = 0.25;
            style.spacing.scroll.active_handle_opacity = 0.7;
            style.spacing.scroll.interact_background_opacity = 0.55;
            style.spacing.scroll.interact_handle_opacity = 1.0;
            style.spacing.scroll.handle_min_length = 32.0;
            style.drag_value_text_style = TextStyle::Button;
            style.text_styles.insert(
                TextStyle::Heading,
                FontId::new(FONT_TITLE, FontFamily::Proportional),
            );
            style.text_styles.insert(
                TextStyle::Body,
                FontId::new(FONT_UI, FontFamily::Proportional),
            );
            style.text_styles.insert(
                TextStyle::Button,
                FontId::new(FONT_BUTTON, FontFamily::Proportional),
            );
            style.text_styles.insert(
                TextStyle::Small,
                FontId::new(FONT_SMALL, FontFamily::Proportional),
            );
            style.text_styles.insert(
                TextStyle::Monospace,
                FontId::new(FONT_CODE, FontFamily::Monospace),
            );
        });
    }
}

/// Apply an effective appearance to the egui context.
///
/// A fixed light/dark theme forces egui's theme preference and installs the
/// palette-derived visuals for that theme, so OS theme changes cannot
/// overwrite it. `System` restores the built-in styles and hands control back
/// to egui's system-theme following.
pub fn apply_appearance(ctx: &Context, palette: &Palette, fixed: bool, dark: bool) {
    apply_builtin_styles(ctx);
    if fixed {
        let theme = if dark { Theme::Dark } else { Theme::Light };
        ctx.set_theme(if dark {
            ThemePreference::Dark
        } else {
            ThemePreference::Light
        });
        ctx.set_visuals_of(theme, make_visuals(palette));
    } else {
        ctx.set_theme(ThemePreference::System);
    }
}

fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let windows_dir = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let fonts_dir = windows_dir.join("Fonts");

    if let Ok(bytes) = std::fs::read(fonts_dir.join("segoeui.ttf")) {
        fonts.font_data.insert(
            "Segoe UI".to_string(),
            Arc::new(FontData::from_owned(bytes)),
        );
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "Segoe UI".to_string());
    }
    if let Ok(bytes) = std::fs::read(fonts_dir.join("consola.ttf")) {
        fonts.font_data.insert(
            "Consolas".to_string(),
            Arc::new(FontData::from_owned(bytes)),
        );
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "Consolas".to_string());
    }
    ctx.set_fonts(fonts);
}

fn make_visuals(palette: &Palette) -> Visuals {
    let mut visuals = if palette.dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    visuals.panel_fill = palette.panel_bg;
    visuals.window_fill = palette.panel_bg;
    visuals.extreme_bg_color = palette.field_bg;
    visuals.faint_bg_color = palette.hover_bg;
    visuals.code_bg_color = palette.field_bg;
    visuals.selection.bg_fill = palette.selected_bg;
    visuals.selection.stroke = Stroke::new(HAIRLINE_WIDTH, palette.accent);
    visuals.hyperlink_color = palette.accent;
    visuals.error_fg_color = palette.danger;
    visuals.window_stroke = Stroke::new(HAIRLINE_WIDTH, palette.border);
    visuals.window_corner_radius = CornerRadius::same(RADIUS_CONTAINER);
    visuals.menu_corner_radius = CornerRadius::same(RADIUS_CONTROL);
    visuals.window_shadow = Shadow::NONE;
    visuals.popup_shadow = Shadow::NONE;

    visuals.widgets.noninteractive.bg_fill = palette.panel_bg;
    visuals.widgets.noninteractive.weak_bg_fill = palette.panel_bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(HAIRLINE_WIDTH, palette.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(HAIRLINE_WIDTH, palette.text);

    // `bg_fill` is used by the scroll-bar handle; the custom controls use
    // `weak_bg_fill` for their resting button colour.
    visuals.widgets.inactive.bg_fill = palette.border_strong;
    visuals.widgets.inactive.weak_bg_fill = palette.button_bg;
    visuals.widgets.inactive.bg_stroke = Stroke::new(HAIRLINE_WIDTH, palette.button_border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(HAIRLINE_WIDTH, palette.text);

    visuals.widgets.hovered.bg_fill = palette.accent;
    visuals.widgets.hovered.weak_bg_fill = palette.button_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(HAIRLINE_WIDTH, palette.border_strong);
    visuals.widgets.hovered.fg_stroke = Stroke::new(HAIRLINE_WIDTH, palette.text);

    visuals.widgets.active.bg_fill = palette.accent_pressed;
    visuals.widgets.active.weak_bg_fill = palette.button_active;
    visuals.widgets.active.bg_stroke = Stroke::new(HAIRLINE_WIDTH, palette.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(HAIRLINE_WIDTH, palette.text);

    visuals.widgets.open.bg_fill = palette.button_hover;
    visuals.widgets.open.weak_bg_fill = palette.button_hover;
    visuals.widgets.open.bg_stroke = Stroke::new(HAIRLINE_WIDTH, palette.border_strong);
    visuals.widgets.open.fg_stroke = Stroke::new(HAIRLINE_WIDTH, palette.text);

    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.corner_radius = CornerRadius::same(RADIUS_CONTROL);
    }
    visuals
}

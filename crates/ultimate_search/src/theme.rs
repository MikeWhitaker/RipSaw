use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{
    self, Color32, Context, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle,
    Theme, Visuals,
};

use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

/// Colours shared by egui widgets and the custom-painted result rows.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    pub panel_bg: Color32,
    pub results_bg: Color32,
    pub input_bg: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub header: Color32,
    pub highlight_bg: Color32,
    pub selection_bg: Color32,
    pub hover_bg: Color32,
    pub error: Color32,
    pub gap: Color32,
    pub border: Color32,
    pub button_bg: Color32,
    pub button_hover: Color32,
    pub button_active: Color32,
    pub accent: Color32,
}

impl Palette {
    pub fn for_dark(dark: bool) -> Palette {
        if dark {
            Palette {
                dark,
                panel_bg: Color32::from_rgb(0x25, 0x25, 0x26),
                results_bg: Color32::from_rgb(0x1e, 0x1e, 0x1e),
                input_bg: Color32::from_rgb(0x2b, 0x2d, 0x30),
                text: Color32::from_rgb(0xe6, 0xe6, 0xe6),
                muted: Color32::from_rgb(0x9a, 0x9a, 0x9a),
                header: Color32::from_rgb(0xd7, 0xba, 0x7d),
                highlight_bg: Color32::from_rgb(0x3a, 0x5f, 0x8a),
                selection_bg: Color32::from_rgb(0x2b, 0x3e, 0x55),
                hover_bg: Color32::from_rgb(0x2a, 0x2d, 0x31),
                error: Color32::from_rgb(0xff, 0x7b, 0x7b),
                gap: Color32::from_rgb(0x8a, 0x8a, 0x8a),
                border: Color32::from_rgb(0x3c, 0x3c, 0x3c),
                button_bg: Color32::from_rgb(0x33, 0x36, 0x38),
                button_hover: Color32::from_rgb(0x3f, 0x43, 0x47),
                button_active: Color32::from_rgb(0x4a, 0x4f, 0x54),
                accent: Color32::from_rgb(0x64, 0xb5, 0xf6),
            }
        } else {
            Palette {
                dark,
                panel_bg: Color32::from_rgb(0xf0, 0xf0, 0xf0),
                results_bg: Color32::from_rgb(0xff, 0xff, 0xff),
                input_bg: Color32::from_rgb(0xff, 0xff, 0xff),
                text: Color32::from_rgb(0x1f, 0x1f, 0x1f),
                muted: Color32::from_rgb(0x6a, 0x6a, 0x6a),
                header: Color32::from_rgb(0x9a, 0x4a, 0x00),
                highlight_bg: Color32::from_rgb(0xba, 0xd7, 0xff),
                selection_bg: Color32::from_rgb(0xdc, 0xeb, 0xff),
                hover_bg: Color32::from_rgb(0xee, 0xf4, 0xfb),
                error: Color32::from_rgb(0xb0, 0x00, 0x20),
                gap: Color32::from_rgb(0x8a, 0x8a, 0x8a),
                border: Color32::from_rgb(0xb8, 0xb8, 0xb8),
                button_bg: Color32::from_rgb(0xe6, 0xe6, 0xe6),
                button_hover: Color32::from_rgb(0xda, 0xda, 0xda),
                button_active: Color32::from_rgb(0xcf, 0xcf, 0xcf),
                accent: Color32::from_rgb(0x0a, 0x5f, 0xb8),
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
    for theme in [Theme::Light, Theme::Dark] {
        let palette = Palette::for_dark(theme == Theme::Dark);
        ctx.style_mut_of(theme, |style| {
            style.visuals = make_visuals(&palette);
            style.spacing.item_spacing = egui::vec2(6.0, 4.0);
            style.spacing.button_padding = egui::vec2(8.0, 3.0);
            style.spacing.interact_size = egui::vec2(40.0, 22.0);
            style.text_styles.insert(
                TextStyle::Heading,
                FontId::new(16.0, FontFamily::Proportional),
            );
            style
                .text_styles
                .insert(TextStyle::Body, FontId::new(13.0, FontFamily::Proportional));
            style.text_styles.insert(
                TextStyle::Button,
                FontId::new(13.0, FontFamily::Proportional),
            );
            style.text_styles.insert(
                TextStyle::Small,
                FontId::new(11.0, FontFamily::Proportional),
            );
            style.text_styles.insert(
                TextStyle::Monospace,
                FontId::new(13.0, FontFamily::Monospace),
            );
        });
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
    visuals.extreme_bg_color = palette.input_bg;
    visuals.faint_bg_color = palette.hover_bg;
    visuals.code_bg_color = palette.input_bg;
    visuals.selection.bg_fill = palette.selection_bg;
    visuals.selection.stroke = Stroke::new(1.0_f32, palette.accent);
    visuals.hyperlink_color = palette.accent;
    visuals.error_fg_color = palette.error;
    visuals.window_stroke = Stroke::new(1.0_f32, palette.border);
    visuals.window_corner_radius = egui::CornerRadius::same(0);
    visuals.menu_corner_radius = egui::CornerRadius::same(0);

    visuals.widgets.noninteractive.bg_fill = palette.panel_bg;
    visuals.widgets.noninteractive.weak_bg_fill = palette.panel_bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, palette.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, palette.text);

    visuals.widgets.inactive.bg_fill = palette.button_bg;
    visuals.widgets.inactive.weak_bg_fill = palette.button_bg;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, palette.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, palette.text);

    visuals.widgets.hovered.bg_fill = palette.button_hover;
    visuals.widgets.hovered.weak_bg_fill = palette.button_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, palette.accent);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, palette.text);

    visuals.widgets.active.bg_fill = palette.button_active;
    visuals.widgets.active.weak_bg_fill = palette.button_active;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, palette.border);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, palette.text);

    visuals.widgets.open.bg_fill = palette.button_hover;
    visuals.widgets.open.weak_bg_fill = palette.button_hover;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, palette.border);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, palette.text);

    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.corner_radius = egui::CornerRadius::same(0);
    }
    visuals
}

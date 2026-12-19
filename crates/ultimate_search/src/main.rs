#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod open;
mod settings;
mod theme;

fn main() -> Result<(), eframe::Error> {
    let startup = settings::Startup::from_env();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("UltimateSearch")
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([780.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native(
        "UltimateSearch",
        options,
        Box::new(move |cc| Ok(Box::new(app::UltimateSearchApp::new(cc, startup)))),
    )
}

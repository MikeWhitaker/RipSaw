#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod file_pane;
mod fileops;
mod open;
#[cfg(feature = "perf-instrument")]
mod perf;
mod settings;
mod storage;
mod suggestions;
mod theme;
mod themes;
mod wake;
mod widgets;

fn main() -> Result<(), eframe::Error> {
    #[cfg(feature = "perf-instrument")]
    perf::init();

    #[cfg(feature = "perf-instrument")]
    let startup_started = std::time::Instant::now();
    let startup = settings::Startup::from_env();
    #[cfg(feature = "perf-instrument")]
    perf::log(
        "startup_config_done",
        &format!(
            "\"duration_ms\":{:.3},\"auto_start\":{},\"root\":{},\"pattern\":{}",
            startup_started.elapsed().as_secs_f64() * 1000.0,
            startup.auto_start,
            perf::jstr(&startup.root),
            perf::jstr(&startup.pattern)
        ),
    );
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))
        .expect("bundled app icon is not a valid PNG");
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("RipSaw")
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([780.0, 480.0])
            .with_icon(icon),
        ..Default::default()
    };
    #[cfg(feature = "perf-instrument")]
    perf::log("before_run_native", "");
    let result = eframe::run_native(
        "RipSaw",
        options,
        Box::new(move |cc| Ok(Box::new(app::RipSawApp::new(cc, startup)))),
    );
    #[cfg(feature = "perf-instrument")]
    perf::log("run_native_returned", "");
    result
}

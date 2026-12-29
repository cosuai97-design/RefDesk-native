#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cache;
mod model;
mod storage;
mod tools;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 780.0])
            .with_min_inner_size([480.0, 320.0])
            .with_title("RefDesk Native 0.2 (Portable)")
            .with_drag_and_drop(true),
        ..Default::default()
    };

    eframe::run_native(
        "RefDesk Native",
        options,
        Box::new(|cc| Ok(Box::new(app::RefDeskApp::new(cc)))),
    )
}

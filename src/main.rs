// Release builds on Windows should not open a console window.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui::{IconData, ViewportBuilder};
use furigana_overlay::app;

fn icon() -> IconData {
    let image = image::load_from_memory(include_bytes!("../assets/icon.png")).expect("the icon is a valid PNG").into_rgba8();
    let (width, height) = image.dimensions();
    IconData { rgba: image.into_raw(), width, height }
}

fn main() -> eframe::Result {
    #[cfg(windows)]
    if std::env::args().nth(1).as_deref() == Some(furigana_overlay::firewall::ARGUMENT) {
        let changed = furigana_overlay::firewall::change(furigana_overlay::phone::PORTS);
        std::process::exit(i32::from(!changed));
    }
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title(format!("Furigana Overlay {}", furigana_overlay::VERSION))
            .with_app_id("furigana-overlay")
            .with_inner_size(app::WINDOW)
            .with_min_inner_size([480.0, 360.0])
            .with_icon(icon())
            // Lets the overlay window be see-through; this window paints its own background.
            .with_transparent(true),
        ..Default::default()
    };
    eframe::run_native("Furigana Overlay", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}

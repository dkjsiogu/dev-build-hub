mod actions;
mod app;
mod fonts;
mod icon;
mod rings;
mod state;
mod theme;
mod views;
mod widgets;
mod worker;

use app::StratosApp;
use egui::ViewportBuilder;

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 3 && args[1] == "--export-icon" {
        let size = 256u32;
        let rgba = icon::generate_rgba(size);
        if let Some(img) = image::RgbaImage::from_raw(size, size, rgba) {
            if let Some(parent) = std::path::Path::new(&args[2]).parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(err) = img.save(&args[2]) {
                eprintln!("failed to export icon: {err}");
                std::process::exit(1);
            }
        }
        return Ok(());
    }

    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("Stratos")
            .with_app_id("stratos")
            .with_inner_size([1360.0, 840.0])
            .with_min_inner_size([960.0, 620.0])
            .with_icon(icon::window_icon()),
        ..Default::default()
    };

    eframe::run_native(
        "STRATOS",
        options,
        Box::new(|cc| Ok(Box::new(StratosApp::new(cc)))),
    )
}

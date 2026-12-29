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
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

fn acquire_single_instance_lock() -> Option<File> {
    if std::env::var_os("STRATOS_ALLOW_MULTI_INSTANCE").is_some_and(|v| v == "1") {
        return None;
    }
    let cache_dir = stratos_core::config::cache_dir().ok()?;
    let _ = fs::create_dir_all(&cache_dir);
    let lock_path = cache_dir.join("stratos-ui.lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = match options.open(&lock_path) {
        Ok(f) => f,
        Err(err) => {
            eprintln!("警告：无法打开单实例锁文件（{err}），将继续启动");
            return None;
        }
    };
    match file.try_lock() {
        Ok(()) => Some(file),
        Err(TryLockError::WouldBlock) => {
            let focus_path = cache_dir.join("stratos-ui.focus");
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .to_string();
            let mut fopts = OpenOptions::new();
            fopts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                fopts.mode(0o600);
            }
            if let Ok(mut focus_file) = fopts.open(&focus_path) {
                let _ = focus_file.write_all(stamp.as_bytes());
            }
            eprintln!("Stratos 已在运行，已唤起现有窗口");
            std::process::exit(0);
        }
        Err(TryLockError::Error(err)) => {
            eprintln!("警告：单实例锁检测失败（{err}），将继续启动");
            None
        }
    }
}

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

    let _instance_lock = acquire_single_instance_lock();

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

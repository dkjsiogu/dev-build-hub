use egui::{FontData, FontDefinitions, FontFamily};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Dynamically discovers crisp system Latin, Monospace, and CJK fonts without
/// hardcoding any user-specific path. Falls back gracefully to egui defaults.
pub fn install_system_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    // 1) Crisp sans-serif UI primary (falls back to egui's built-in Ubuntu/Hack if none found)
    if let Some((name, data)) = find_first_font(&ui_sans_candidates()) {
        fonts.font_data.insert(name.clone(), Arc::new(data));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, name);
    }

    // 2) Crisp developer monospace (JetBrainsMono -> FiraCode -> DejaVuSansMono)
    if let Some((name, data)) = find_first_font(&mono_candidates()) {
        fonts.font_data.insert(name.clone(), Arc::new(data));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, name);
    }

    // 3) Single shared CJK fallback Arc (avoids duplicating a ~19 MB TTC font buffer & parser)
    if let Some(cjk_path) = find_first_path(&cjk_candidates()) {
        if let Ok(bytes) = std::fs::read(&cjk_path) {
            let is_noto_ttc = cjk_path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains("NotoSansCJK") && n.ends_with(".ttc"));
            let mut cjk_font = FontData::from_owned(bytes);
            if is_noto_ttc {
                cjk_font.index = 2; // Noto Sans CJK SC
            }
            let cjk_arc = Arc::new(cjk_font);
            fonts.font_data.insert("cjk".to_owned(), cjk_arc);
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                let list = fonts.families.entry(family).or_default();
                let pos = list.len().min(1);
                list.insert(pos, "cjk".to_owned());
            }
        }
    }

    ctx.set_fonts(fonts);
}

fn home_font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(home);
        dirs.push(h.join(".local/share/fonts"));
        dirs.push(h.join(".fonts"));
    }
    dirs.push(PathBuf::from("/usr/local/share/fonts"));
    dirs.push(PathBuf::from("/usr/share/fonts"));
    dirs
}

fn ui_sans_candidates() -> Vec<PathBuf> {
    let rels = [
        "Inter/Inter-Regular.ttf",
        "opentype/inter/Inter-Regular.otf",
        "truetype/inter/Inter-Regular.ttf",
        "truetype/ubuntu/Ubuntu-R.ttf",
        "truetype/noto/NotoSans-Regular.ttf",
        "truetype/dejavu/DejaVuSans.ttf",
        "truetype/liberation/LiberationSans-Regular.ttf",
    ];
    expand_candidates(&rels)
}

fn mono_candidates() -> Vec<PathBuf> {
    let rels = [
        "JetBrainsMono/JetBrainsMonoNerdFontMono-Regular.ttf",
        "JetBrainsMono/JetBrainsMonoNerdFont-Regular.ttf",
        "JetBrainsMono/JetBrainsMono-Regular.ttf",
        "truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
        "truetype/firacode/FiraCode-Regular.ttf",
        "truetype/dejavu/DejaVuSansMono.ttf",
        "truetype/liberation/LiberationMono-Regular.ttf",
    ];
    expand_candidates(&rels)
}

fn cjk_candidates() -> Vec<PathBuf> {
    let rels = [
        "opentype/noto/NotoSansCJK-Regular.ttc",
        "noto-cjk/NotoSansCJK-Regular.ttc",
        "truetype/noto/NotoSansCJK-Regular.ttc",
        "opentype/noto/NotoSansCJK-Bold.ttc",
        "truetype/wqy/wqy-microhei.ttc",
        "truetype/wqy/wqy-zenhei.ttc",
        "truetype/droid/DroidSansFallbackFull.ttf",
    ];
    expand_candidates(&rels)
}

fn expand_candidates(rels: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for base in home_font_dirs() {
        for r in rels {
            out.push(base.join(r));
        }
    }
    out
}

fn find_first_path(paths: &[PathBuf]) -> Option<PathBuf> {
    paths.iter().find(|p| p.is_file()).cloned()
}

fn find_first_font(paths: &[PathBuf]) -> Option<(String, FontData)> {
    for path in paths {
        if let Some(data) = load_font_file(path) {
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("system-font")
                .to_string();
            return Some((name, data));
        }
    }
    None
}

fn load_font_file(path: &Path) -> Option<FontData> {
    if !path.is_file() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some(FontData::from_owned(bytes))
}

use egui::{FontData, FontDefinitions, FontFamily};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

/// Dynamically discovers crisp system Latin, Monospace, and CJK fonts without
/// hardcoding any user-specific path. Uses `fc-match` for distro portability
/// and deduplicates file reads by canonical path.
pub fn install_system_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut loaded_faces: HashMap<(PathBuf, u32), String> = HashMap::new();
    let mut raw_cache: HashMap<PathBuf, Arc<[u8]>> = HashMap::new();

    // 1) Crisp sans-serif UI primary (fast-path Inter -> fc-match -> fallback list)
    let sans_spec = find_first_spec(&ui_sans_fast_candidates(), false)
        .or_else(|| fc_match_font("sans-serif"))
        .or_else(|| find_first_spec(&ui_sans_fallback_candidates(), false));
    if let Some((path, index)) = sans_spec {
        if let Some(name) =
            insert_font_dedup(&mut fonts, &mut loaded_faces, &mut raw_cache, &path, index, None)
        {
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, name);
        }
    }

    // 2) Crisp developer monospace (fast-path JetBrainsMono -> fc-match -> fallback list)
    let mono_spec = find_first_spec(&mono_fast_candidates(), false)
        .or_else(|| fc_match_font("monospace"))
        .or_else(|| find_first_spec(&mono_fallback_candidates(), false));
    if let Some((path, index)) = mono_spec {
        if let Some(name) =
            insert_font_dedup(&mut fonts, &mut loaded_faces, &mut raw_cache, &path, index, None)
        {
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .insert(0, name);
        }
    }

    // 3) Single shared CJK fallback Arc (fc-match first -> fallback list; zero duplicate TTC load)
    let cjk_spec =
        fc_match_font("sans-serif:lang=zh-cn").or_else(|| find_first_spec(&cjk_candidates(), true));
    if let Some((path, index)) = cjk_spec {
        if let Some(cjk_name) = insert_font_dedup(
            &mut fonts,
            &mut loaded_faces,
            &mut raw_cache,
            &path,
            index,
            Some("cjk"),
        ) {
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                let list = fonts.families.entry(family).or_default();
                if !list.iter().any(|existing| existing == &cjk_name) {
                    let pos = list.len().min(1);
                    list.insert(pos, cjk_name.clone());
                }
            }
        }
    }

    ctx.set_fonts(fonts);
}

fn insert_font_dedup(
    fonts: &mut FontDefinitions,
    loaded_faces: &mut HashMap<(PathBuf, u32), String>,
    raw_cache: &mut HashMap<PathBuf, Arc<[u8]>>,
    path: &Path,
    index: u32,
    preferred_name: Option<&str>,
) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let canon = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if let Some(existing) = loaded_faces.get(&(canon.clone(), index)) {
        return Some(existing.clone());
    }

    let bytes = if let Some(cached) = raw_cache.get(&canon) {
        Arc::clone(cached)
    } else {
        let owned: Arc<[u8]> = Arc::from(std::fs::read(&canon).ok()?);
        raw_cache.insert(canon.clone(), Arc::clone(&owned));
        owned
    };

    let base_name = preferred_name.map(ToOwned::to_owned).unwrap_or_else(|| {
        let stem = canon
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("system-font");
        if index == 0 {
            stem.to_owned()
        } else {
            format!("{stem}-{index}")
        }
    });
    let mut name = base_name.clone();
    let mut suffix = 1usize;
    while fonts.font_data.contains_key(&name) {
        name = format!("{base_name}-{suffix}");
        suffix += 1;
    }

    let mut data = FontData::from_owned(bytes.as_ref().to_vec());
    data.index = index;
    fonts.font_data.insert(name.clone(), Arc::new(data));
    loaded_faces.insert((canon, index), name.clone());
    Some(name)
}

fn fc_match_font(pattern: &str) -> Option<(PathBuf, u32)> {
    let out = Command::new("fc-match")
        .args(["-f", "%{file}|%{index}\n", pattern])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let (path, index) = parse_fc_match_output(&stdout)?;
    path.is_file().then_some((path, index))
}

fn parse_fc_match_output(raw: &str) -> Option<(PathBuf, u32)> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let (path_str, index) = match line.rsplit_once('|') {
        Some((p, idx_s)) => match idx_s.trim().parse::<u32>() {
            Ok(idx) => (p.trim(), idx),
            Err(_) => (line, 0),
        },
        None => (line, 0),
    };
    if path_str.is_empty() {
        return None;
    }
    Some((PathBuf::from(path_str), index))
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

fn ui_sans_fast_candidates() -> Vec<PathBuf> {
    expand_candidates(&[
        "Inter/Inter-Regular.ttf",
        "opentype/inter/Inter-Regular.otf",
        "truetype/inter/Inter-Regular.ttf",
    ])
}

fn ui_sans_fallback_candidates() -> Vec<PathBuf> {
    expand_candidates(&[
        "truetype/ubuntu/Ubuntu-R.ttf",
        "truetype/noto/NotoSans-Regular.ttf",
        "truetype/dejavu/DejaVuSans.ttf",
        "truetype/liberation/LiberationSans-Regular.ttf",
    ])
}

fn mono_fast_candidates() -> Vec<PathBuf> {
    expand_candidates(&[
        "JetBrainsMono/JetBrainsMonoNerdFontMono-Regular.ttf",
        "JetBrainsMono/JetBrainsMonoNerdFont-Regular.ttf",
        "JetBrainsMono/JetBrainsMono-Regular.ttf",
        "truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
    ])
}

fn mono_fallback_candidates() -> Vec<PathBuf> {
    expand_candidates(&[
        "truetype/firacode/FiraCode-Regular.ttf",
        "truetype/dejavu/DejaVuSansMono.ttf",
        "truetype/liberation/LiberationMono-Regular.ttf",
    ])
}

fn cjk_candidates() -> Vec<PathBuf> {
    expand_candidates(&[
        "opentype/noto/NotoSansCJK-Regular.ttc",
        "noto-cjk/NotoSansCJK-Regular.ttc",
        "truetype/noto/NotoSansCJK-Regular.ttc",
        "opentype/noto/NotoSansCJK-Bold.ttc",
        "truetype/wqy/wqy-microhei.ttc",
        "truetype/wqy/wqy-zenhei.ttc",
        "truetype/droid/DroidSansFallbackFull.ttf",
    ])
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

fn find_first_spec(paths: &[PathBuf], infer_noto_index: bool) -> Option<(PathBuf, u32)> {
    let path = paths.iter().find(|p| p.is_file())?.clone();
    let index = if infer_noto_index
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.contains("NotoSansCJK") && n.ends_with(".ttc"))
    {
        2 // Noto Sans CJK SC
    } else {
        0
    };
    Some((path, index))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_fc_match_handles_index_and_defaults() {
        assert_eq!(
            parse_fc_match_output("/usr/share/fonts/noto/NotoSansCJK-Regular.ttc|2\n"),
            Some((PathBuf::from("/usr/share/fonts/noto/NotoSansCJK-Regular.ttc"), 2))
        );
        assert_eq!(
            parse_fc_match_output("/usr/share/fonts/DejaVuSans.ttf\n"),
            Some((PathBuf::from("/usr/share/fonts/DejaVuSans.ttf"), 0))
        );
        assert_eq!(
            parse_fc_match_output("/weird/dir|name/font.ttf|1"),
            Some((PathBuf::from("/weird/dir|name/font.ttf"), 1))
        );
        assert_eq!(
            parse_fc_match_output("/weird/font.ttf|notanumber"),
            Some((PathBuf::from("/weird/font.ttf|notanumber"), 0))
        );
        assert_eq!(parse_fc_match_output("   \n"), None);
    }
}

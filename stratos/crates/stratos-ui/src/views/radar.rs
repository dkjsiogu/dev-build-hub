//! 存储页：极简 R2 10 GB 配额总览、四前缀分布表与 MC 预热包清单（零卡片堆叠）。

use crate::actions::UiAction;
use crate::state::AppState;
use crate::theme::Palette;
use crate::widgets::{
    fmt_age, fmt_bytes, hairline_h, primary_button, thin_segmented_bar, BarSegment, Icon,
};
use egui::{Align, Layout, RichText, ScrollArea, Sense, Ui, vec2};

pub fn show_radar(ui: &mut Ui, state: &mut AppState, p: Palette, actions: &mut Vec<UiAction>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("存储与缓存").size(24.0).color(p.ink));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if primary_button(
                ui,
                p,
                Some(Icon::Refresh),
                if state.r2_loading { "扫描中…" } else { "实测桶容量" },
                !state.r2_loading,
            )
            .clicked()
            {
                actions.push(UiAction::RefreshR2 { force: true });
            }
        });
    });

    ui.add_space(16.0);

    let Some(r2) = &state.r2_report else {
        ui.label(
            RichText::new(if state.r2_loading {
                "正在读取 Cloudflare R2 存储分布…"
            } else {
                "尚未读取 R2 快照"
            })
            .size(13.5)
            .color(p.sub),
        );
        return;
    };

    if let Some(warn) = &r2.warning {
        ui.label(RichText::new(warn).size(13.0).color(p.warn));
        ui.add_space(10.0);
    }

    // Hero numeral directly on canvas
    let quota_col = if r2.used_pct >= 90.0 {
        p.danger
    } else if r2.used_pct >= 75.0 {
        p.warn
    } else {
        p.ink
    };

    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(fmt_bytes(r2.total_bytes))
                .size(36.0)
                .color(quota_col),
        );
        ui.add_space(8.0);
        ui.vertical(|ui| {
            ui.add_space(10.0);
            ui.label(
                RichText::new(format!(
                    "/ {} 免费配额（已用 {:.1}%）",
                    fmt_bytes(r2.quota_bytes),
                    r2.used_pct
                ))
                .size(14.0)
                .color(p.sub),
            );
            ui.label(
                RichText::new(format!(
                    "共 {} 个对象 · {} · 更新于 {}",
                    r2.total_objects,
                    if r2.from_cache { "命中节流缓存" } else { "刚刚实测" },
                    fmt_age(Some(r2.fetched_at))
                ))
                .size(12.0)
                .color(p.dim),
            );
        });
    });

    ui.add_space(14.0);

    // Thin 6px matte segmented quota bar
    let quota = r2.quota_bytes.max(1) as f32;
    let segs: Vec<BarSegment> = r2
        .prefixes
        .iter()
        .map(|pref| BarSegment {
            frac: pref.bytes as f32 / quota,
            color: p.prefix_tone(&pref.prefix),
            label: friendly_prefix(&pref.prefix, &pref.label),
            detail: format!("{} · {} 项", fmt_bytes(pref.bytes), pref.objects),
        })
        .collect();
    thin_segmented_bar(ui, p, ui.available_width().max(240.0), 6.0, &segs);

    ui.add_space(20.0);
    hairline_h(ui, p);
    ui.add_space(16.0);

    ScrollArea::vertical()
        .id_salt("fog_storage_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.label(RichText::new("前缀分布").size(14.5).color(p.ink));
            ui.add_space(10.0);

            for (idx, pref) in r2.prefixes.iter().enumerate() {
                let tone = p.prefix_tone(&pref.prefix);
                ui.horizontal(|ui| {
                    let (dot, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 3.3, tone);
                    ui.label(
                        RichText::new(friendly_prefix(&pref.prefix, &pref.label))
                            .size(13.5)
                            .color(p.ink),
                    );
                    ui.label(RichText::new(&pref.prefix).monospace().size(12.0).color(p.dim));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!(
                                "{}  ·  {:.1}% 配额  ·  {} 项",
                                fmt_bytes(pref.bytes),
                                pref.pct_of_quota,
                                pref.objects
                            ))
                            .monospace()
                            .size(12.5)
                            .color(p.sub),
                        );
                    });
                });
                if idx + 1 < r2.prefixes.len() {
                    ui.add_space(8.0);
                    hairline_h(ui, p);
                    ui.add_space(8.0);
                }
            }

            ui.add_space(24.0);
            hairline_h(ui, p);
            ui.add_space(16.0);

            ui.horizontal(|ui| {
                ui.label(RichText::new("MC 预热包与原版资产包").size(14.5).color(p.ink));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut state.radar_filter)
                            .hint_text("筛选指纹…")
                            .desired_width(180.0),
                    );
                });
            });
            ui.add_space(10.0);

            if r2.packs.is_empty() {
                ui.label(RichText::new("暂无预热包").size(13.0).color(p.dim));
            } else {
                let q = state.radar_filter.trim().to_lowercase();
                let items: Vec<_> = r2
                    .packs
                    .iter()
                    .filter(|pack| {
                        q.is_empty()
                            || pack.key.to_lowercase().contains(&q)
                            || pack.fingerprint_or_key.to_lowercase().contains(&q)
                    })
                    .collect();

                for (idx, pack) in items.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let kind = if pack.kind == "assetpack" {
                            "原版资产包"
                        } else {
                            "MC 预热包"
                        };
                        ui.label(RichText::new(kind).size(13.0).color(p.ink));
                        ui.label(
                            RichText::new(&pack.key)
                                .monospace()
                                .size(12.0)
                                .color(p.sub),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{}  ·  {}",
                                    fmt_bytes(pack.bytes),
                                    fmt_age(pack.last_modified)
                                ))
                                .monospace()
                                .size(12.0)
                                .color(p.dim),
                            );
                        });
                    });
                    if idx + 1 < items.len() {
                        ui.add_space(8.0);
                        hairline_h(ui, p);
                        ui.add_space(8.0);
                    }
                }
            }
        });
}

fn friendly_prefix(prefix: &str, fallback: &str) -> String {
    if prefix.starts_with("pack/") {
        "MC 预热与资产包".to_owned()
    } else if prefix.starts_with("cache/") {
        "Gradle 构建缓存".to_owned()
    } else if prefix.starts_with("sccache/rust") {
        "Rust 跨仓缓存".to_owned()
    } else if prefix.starts_with("sccache/cpp") {
        "C/C++ 跨仓缓存".to_owned()
    } else if prefix.starts_with("other/") {
        "其他".to_owned()
    } else {
        fallback.to_owned()
    }
}

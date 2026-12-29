//! 产物库与多格式直读视图（雾蓝克制风格）：
//! 统一汇总并实时同步所有 AI Agent CLI 与桌面端拉取的产物包，支持：
//! 1. 截图画廊 + 全屏缩放 / 双图对比灯箱
//! 2. MC 无头验收场景报告清单（直达 JSON / 对应截图）
//! 3. JSON（自动美化）/ 日志 / Markdown / 文本内置阅读器（关键字筛选、防泄密脱敏、限流截断）
//! 4. Mod JAR / STM32 固件 / 可执行文件 / 归档包成品表（一键打开目录 / 复制路径）

use crate::actions::UiAction;
use crate::state::{AppState, ArtifactViewTab, LightboxState};
use crate::theme::{Palette, R, R_CARD};
use crate::widgets::{
    fmt_age, fmt_bytes, hairline_h, open_external, paint_active_bar, paint_row_bg, primary_button,
    secondary_button, status_dot, text_button, Icon,
};
use egui::{
    Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea, Sense, Stroke, Ui,
    Vec2, pos2, vec2,
};
use std::path::{Path, PathBuf};
use stratos_core::model::{
    ArtifactBundle, ArtifactFileEntry, ArtifactFileKind, HeadlessReport,
};

const TEXT_PREVIEW_CAP: usize = 256 * 1024;

/// 顶层「产物」页面：左侧跨项目产物包列表 + 右侧多格式直读区。
pub fn show_artifacts_page(
    ui: &mut Ui,
    state: &mut AppState,
    p: Palette,
    actions: &mut Vec<UiAction>,
) {
    if state.artifact_bundles.is_empty() {
        ui.add_space(56.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("暂无本地产物记录").size(22.0).color(p.ink));
            ui.add_space(8.0);
            ui.label(
                RichText::new(
                    "AI Agent 执行 stratos pull / run --pull / headless --pull 后，产物会自动实时同步到这里供直接查看。",
                )
                .size(13.5)
                .color(p.sub),
            );
            ui.add_space(16.0);
            if secondary_button(ui, p, Some(Icon::Refresh), "刷新索引", true).clicked() {
                actions.push(UiAction::RefreshArtifacts);
            }
        });
        return;
    }

    let avail = ui.available_size();
    let list_w = (avail.x * 0.28).clamp(244.0, 310.0);
    let gap = 22.0;
    let total_rect = ui.allocate_exact_size(avail, Sense::hover()).0;

    let left_rect = egui::Rect::from_min_max(
        total_rect.min,
        pos2(total_rect.left() + list_w, total_rect.bottom()),
    );
    let div_x = left_rect.right() + gap * 0.5;
    ui.painter().line_segment(
        [pos2(div_x, total_rect.top()), pos2(div_x, total_rect.bottom())],
        Stroke::new(1.0_f32, p.hairline),
    );
    let right_rect = egui::Rect::from_min_max(
        pos2(left_rect.right() + gap, total_rect.top()),
        total_rect.max,
    );

    // ------------------------------------------------------------------
    // 左侧：跨项目产物包列表 + 项目筛选条
    // ------------------------------------------------------------------
    let mut picked_id: Option<String> = None;
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(left_rect)
            .layout(Layout::top_down(Align::LEFT)),
        |ui| {
            let hdr_rect = ui.allocate_exact_size(vec2(list_w, 28.0), Sense::hover()).0;
            ui.allocate_new_ui(
                egui::UiBuilder::new()
                    .max_rect(hdr_rect)
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    ui.label(RichText::new("产物库").size(22.0).color(p.ink));
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(state.artifact_bundles.len().to_string())
                            .monospace()
                            .size(12.5)
                            .color(p.dim),
                    );
                },
            );
            let missing_count = state.artifact_bundles.iter().filter(|b| !b.exists).count();
            ui.allocate_new_ui(
                egui::UiBuilder::new()
                    .max_rect(hdr_rect)
                    .layout(Layout::right_to_left(Align::Center)),
                |ui| {
                    if text_button(ui, p, "刷新", true).clicked() {
                        actions.push(UiAction::RefreshArtifacts);
                    }
                    if missing_count > 0 && text_button(ui, p, "清理失效", true).clicked() {
                        actions.push(UiAction::PruneArtifacts);
                    }
                },
            );

            ui.add_space(10.0);

            ui.add(
                egui::TextEdit::singleline(&mut state.bundle_list_search)
                    .hint_text("#运行号 / 项目 / 工作流…")
                    .desired_width(list_w),
            );
            ui.add_space(8.0);

            // 项目筛选芯片（去重保序，零 clone，直接 == 比较规范路径）
            let mut project_choice_indices: Vec<usize> = Vec::new();
            for (idx, b) in state.artifact_bundles.iter().enumerate() {
                if !project_choice_indices
                    .iter()
                    .any(|&i| state.artifact_bundles[i].project_path == b.project_path)
                {
                    project_choice_indices.push(idx);
                }
            }
            if project_choice_indices.len() > 1 {
                let mut next_filter: Option<Option<PathBuf>> = None;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 5.0);
                    let all_active = state.artifact_project_filter.is_none();
                    if filter_pill(ui, p, "全部", all_active).clicked() {
                        next_filter = Some(None);
                    }
                    for &choice_idx in &project_choice_indices {
                        let b = &state.artifact_bundles[choice_idx];
                        let active = state
                            .artifact_project_filter
                            .as_deref()
                            .is_some_and(|f| f == b.project_path);
                        if filter_pill(ui, p, &b.project_name, active).clicked() {
                            next_filter = Some(Some(b.project_path.clone()));
                        }
                    }
                });
                if let Some(f) = next_filter {
                    state.artifact_project_filter = f;
                }
                ui.add_space(8.0);
            }

            hairline_h(ui, p);
            ui.add_space(4.0);

            let q = state.bundle_list_search.trim().to_lowercase();
            let filtered_indices: Vec<usize> = state
                .artifact_bundles
                .iter()
                .enumerate()
                .filter(|(_, b)| {
                    if !state
                        .artifact_project_filter
                        .as_deref()
                        .is_none_or(|f| f == b.project_path)
                    {
                        return false;
                    }
                    if q.is_empty() {
                        return true;
                    }
                    let q_no_hash = q.strip_prefix('#').unwrap_or(&q);
                    b.project_name.to_lowercase().contains(&q)
                        || b.run_id.to_string().contains(q_no_hash)
                        || b.workflow
                            .as_deref()
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(&q)
                        || b.branch
                            .as_deref()
                            .unwrap_or("")
                            .to_lowercase()
                            .contains(&q)
                })
                .map(|(idx, _)| idx)
                .collect();

            if let Some(sel) = &state.selected_bundle_id {
                if !filtered_indices
                    .iter()
                    .any(|&i| &state.artifact_bundles[i].id == sel)
                {
                    if let Some(&first_i) = filtered_indices.first() {
                        picked_id = Some(state.artifact_bundles[first_i].id.clone());
                    }
                }
            } else if let Some(&first_i) = filtered_indices.first() {
                picked_id = Some(state.artifact_bundles[first_i].id.clone());
            }

            if filtered_indices.is_empty() {
                ui.add_space(16.0);
                ui.label(RichText::new("没有匹配的产物包").size(12.5).color(p.dim));
                return;
            }

            ScrollArea::vertical()
                .id_salt("fog_artifact_bundles_list")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (pos, &bundle_idx) in filtered_indices.iter().enumerate() {
                        let bundle = &state.artifact_bundles[bundle_idx];
                        let selected = state.selected_bundle_id.as_deref()
                            == Some(bundle.id.as_str())
                            || picked_id.as_deref() == Some(bundle.id.as_str());

                        let (rect, resp) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 58.0), Sense::click());
                        paint_row_bg(ui, p, rect, selected, &resp);
                        if selected {
                            paint_active_bar(ui.painter(), rect, p.accent);
                        }

                        let dot_col = bundle_status_color(bundle, p);
                        let inner = rect.shrink2(vec2(12.0, 0.0));
                        let cy = inner.center().y;
                        let top = egui::Rect::from_min_max(
                            pos2(inner.left(), cy - 18.0),
                            pos2(inner.right(), cy - 1.0),
                        );
                        let bot = egui::Rect::from_min_max(
                            pos2(inner.left() + 16.0, cy + 2.0),
                            pos2(inner.right(), cy + 19.0),
                        );

                        let age = fmt_age(Some(bundle.pulled_at));
                        let age_w = 54.0;
                        let top_left = egui::Rect::from_min_max(
                            top.min,
                            pos2((top.right() - age_w).max(top.left() + 80.0), top.bottom()),
                        );
                        let top_right = egui::Rect::from_min_max(
                            pos2(top_left.right() + 4.0, top.top()),
                            top.max,
                        );

                        ui.allocate_new_ui(
                            egui::UiBuilder::new()
                                .max_rect(top_left)
                                .layout(Layout::left_to_right(Align::Center)),
                            |ui| {
                                status_dot(ui, dot_col, false);
                                ui.add_space(4.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&bundle.project_name)
                                            .size(13.5)
                                            .color(p.ink),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                        ui.allocate_new_ui(
                            egui::UiBuilder::new()
                                .max_rect(top_right)
                                .layout(Layout::right_to_left(Align::Center)),
                            |ui| {
                                ui.label(RichText::new(age).size(11.0).color(p.dim));
                            },
                        );

                        let sub_text = bundle_short_meta(bundle);
                        ui.allocate_new_ui(
                            egui::UiBuilder::new()
                                .max_rect(bot)
                                .layout(Layout::left_to_right(Align::Center)),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(sub_text).size(11.5).color(p.dim),
                                    )
                                    .truncate(),
                                );
                            },
                        );

                        if resp.clicked() {
                            picked_id = Some(bundle.id.clone());
                        }
                        if pos + 1 < filtered_indices.len() {
                            hairline_h(ui, p);
                        }
                    }
                });
        },
    );

    if let Some(id) = picked_id {
        state.select_artifact_bundle(id);
    }

    // ------------------------------------------------------------------
    // 右侧：多格式产物直读画布（按需异步加载明细，零全量克隆）
    // ------------------------------------------------------------------
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(right_rect)
            .layout(Layout::top_down(Align::LEFT)),
        |ui| {
            let Some(sel_id) = state.selected_bundle_id.clone() else {
                ui.add_space(40.0);
                ui.label(RichText::new("请选择左侧的一个产物包").size(13.5).color(p.dim));
                return;
            };

            let detail_matches = state
                .selected_bundle_detail
                .as_ref()
                .is_some_and(|d| d.id == sel_id);
            if detail_matches {
                if let Some(bundle) = state.selected_bundle_detail.take() {
                    show_bundle_reader(ui, state, &bundle, p, actions);
                    state.selected_bundle_detail = Some(bundle);
                }
            } else if let Some((eid, err)) = state.bundle_detail_error.clone() {
                if eid == sel_id {
                    ui.add_space(32.0);
                    ui.label(RichText::new(format!("无法读取产物明细：{err}")).size(13.0).color(p.warn));
                    ui.add_space(10.0);
                    if secondary_button(ui, p, Some(Icon::Refresh), "重试", true).clicked() {
                        state.bundle_detail_error = None;
                    }
                }
            } else {
                ui.add_space(32.0);
                ui.horizontal(|ui| {
                    status_dot(ui, p.accent, state.bundle_detail_loading);
                    ui.label(RichText::new("正在读取产物明细…").size(13.5).color(p.sub));
                });
            }
        },
    );
}

/// 可复用的单产物包阅读器（供顶层「产物」页与项目详情「产物与审图」标签共同调用）。
pub fn show_bundle_reader(
    ui: &mut Ui,
    state: &mut AppState,
    bundle: &ArtifactBundle,
    p: Palette,
    actions: &mut Vec<UiAction>,
) {
    // 1. 头部元数据与操作按钮
    let w = ui.available_width().max(320.0);
    let hdr_rect = ui.allocate_exact_size(vec2(w, 30.0), Sense::hover()).0;
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(hdr_rect)
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            ui.label(RichText::new(&bundle.project_name).size(20.0).color(p.ink));
            if bundle.run_id > 0 {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(format!("#{}", bundle.run_id))
                        .monospace()
                        .size(13.5)
                        .color(p.sub),
                );
            }
            if let Some(wf) = &bundle.workflow {
                let clean = wf.trim_end_matches(" (dev-build-hub)").trim();
                if !clean.is_empty() {
                    ui.add_space(6.0);
                    ui.label(RichText::new(clean).size(13.0).color(p.dim));
                }
            }
            ui.add_space(6.0);
            ui.label(
                RichText::new(source_label(&bundle.source))
                    .size(11.5)
                    .color(p.dim),
            );
        },
    );
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(hdr_rect)
            .layout(Layout::right_to_left(Align::Center)),
        |ui| {
            if secondary_button(ui, p, Some(Icon::Folder), "打开目录", bundle.exists).clicked() {
                open_external(&bundle.root_dir.display().to_string());
            }
            if text_button(ui, p, "复制路径", true).clicked() {
                actions.push(UiAction::CopyText {
                    label: "产物目录路径".to_owned(),
                    text: bundle.root_dir.display().to_string(),
                });
            }
            if bundle.run_id > 0
                && text_button(
                    ui,
                    p,
                    if state.pull_busy { "拉取中…" } else { "重新拉取" },
                    !state.pull_busy,
                )
                .clicked()
            {
                actions.push(UiAction::PullArtifacts {
                    dir: bundle.project_path.clone(),
                    run_id: Some(bundle.run_id),
                    artifact: None,
                    force: true,
                });
            }
        },
    );

    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        ui.label(
            RichText::new(format!(
                "{} 个文件 · {} · 拉取于 {}",
                bundle.total_files,
                fmt_bytes(bundle.total_bytes),
                fmt_age(Some(bundle.pulled_at))
            ))
            .size(12.5)
            .color(p.sub),
        );
        let summary_owned = bundle
            .headless_summary
            .as_ref()
            .cloned()
            .or_else(|| bundle.headless_report.as_ref().map(HeadlessReport::summary));
        if let Some(summary) = summary_owned {
            let lbl = if summary.checks_total > 0 {
                format!(
                    "MC 无头 {}/{} {}",
                    summary.checks_passed,
                    summary.checks_total,
                    if summary.overall_pass { "通过" } else { "未通过" }
                )
            } else if summary.scenarios_total > 0 {
                format!(
                    "MC 无头 {}/{} {}",
                    summary.scenarios_passed,
                    summary.scenarios_total,
                    if summary.overall_pass { "通过" } else { "未通过" }
                )
            } else if summary.overall_pass {
                "MC 无头通过".to_owned()
            } else {
                "MC 无头未通过".to_owned()
            };
            ui.label(
                RichText::new(lbl)
                    .size(12.5)
                    .color(if summary.overall_pass { p.ok } else { p.danger }),
            );
        }
        if let Some(cm) = &bundle.cache_metric {
            let col = if cm.hit_rate_pct.is_some_and(|r| r > 0.0) {
                p.ok
            } else {
                p.sub
            };
            ui.label(RichText::new(&cm.summary_label).monospace().size(12.0).color(col));
        }
    });

    if !bundle.exists {
        ui.add_space(10.0);
        Frame::NONE
            .fill(p.surface)
            .stroke(Stroke::new(1.0_f32, p.hairline))
            .corner_radius(CornerRadius::same(R_CARD))
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("本地目录已不存在（可能已被清理）。可点击右上角「重新拉取」恢复到标准产物库。")
                            .size(12.5)
                            .color(p.warn),
                    );
                    if bundle.run_id > 0
                        && primary_button(
                            ui,
                            p,
                            Some(Icon::Download),
                            "重新拉取到产物库",
                            !state.pull_busy,
                        )
                        .clicked()
                    {
                        actions.push(UiAction::PullArtifacts {
                            dir: bundle.project_path.clone(),
                            run_id: Some(bundle.run_id),
                            artifact: None,
                            force: true,
                        });
                    }
                });
            });
        return;
    }

    // 2. 自动选择最合理的默认子标签 + 分类下划线标签条
    let text_files: Vec<&ArtifactFileEntry> = bundle
        .files
        .iter()
        .filter(|f| f.kind.is_text_readable())
        .collect();
    let binary_files: Vec<&ArtifactFileEntry> = bundle
        .files
        .iter()
        .filter(|f| {
            matches!(
                f.kind,
                ArtifactFileKind::ModJar
                    | ArtifactFileKind::Firmware
                    | ArtifactFileKind::Binary
                    | ArtifactFileKind::Archive
            )
        })
        .collect();
    let image_files: Vec<&ArtifactFileEntry> = bundle
        .files
        .iter()
        .filter(|f| f.kind == ArtifactFileKind::Image)
        .collect();

    let effective_tab = resolve_view_tab(
        state.artifact_view_tab,
        !image_files.is_empty(),
        bundle.headless_report.is_some(),
        !text_files.is_empty(),
        !binary_files.is_empty(),
    );

    ui.add_space(12.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 22.0;
        if !image_files.is_empty() {
            view_tab_btn(
                ui,
                p,
                &format!("截图 ({})", image_files.len()),
                effective_tab == ArtifactViewTab::Images,
                || state.artifact_view_tab = ArtifactViewTab::Images,
            );
        }
        if let Some(report) = &bundle.headless_report {
            let checks_total: usize = report.scenarios.iter().map(|s| s.checks_total).sum();
            let checks_passed: usize = report.scenarios.iter().map(|s| s.checks_passed).sum();
            let lbl = if checks_total > 0 {
                format!("验收报告 ({checks_passed}/{checks_total})")
            } else if report.scenarios.is_empty() {
                "验收报告".to_owned()
            } else {
                let pass = report.scenarios.iter().filter(|s| s.passed).count();
                format!("验收报告 ({pass}/{})", report.scenarios.len())
            };
            view_tab_btn(
                ui,
                p,
                &lbl,
                effective_tab == ArtifactViewTab::Report,
                || state.artifact_view_tab = ArtifactViewTab::Report,
            );
        }
        if !text_files.is_empty() {
            view_tab_btn(
                ui,
                p,
                &format!("文本与报告 ({})", text_files.len()),
                effective_tab == ArtifactViewTab::Text,
                || state.artifact_view_tab = ArtifactViewTab::Text,
            );
        }
        if !binary_files.is_empty() {
            view_tab_btn(
                ui,
                p,
                &format!("构建成品 ({})", binary_files.len()),
                effective_tab == ArtifactViewTab::Binaries,
                || state.artifact_view_tab = ArtifactViewTab::Binaries,
            );
        }
        view_tab_btn(
            ui,
            p,
            &format!("全部文件 ({})", bundle.files.len()),
            effective_tab == ArtifactViewTab::All,
            || state.artifact_view_tab = ArtifactViewTab::All,
        );
    });
    hairline_h(ui, p);
    ui.add_space(12.0);

    // 3. 按当前分类渲染阅读器主体
    match effective_tab {
        ArtifactViewTab::Images => show_images_tab(ui, state, &image_files, p, actions),
        ArtifactViewTab::Report => show_report_tab(ui, state, bundle, p, actions),
        ArtifactViewTab::Text => show_text_tab(ui, state, &text_files, p, actions),
        ArtifactViewTab::Binaries => show_binaries_tab(ui, bundle, &binary_files, p, actions),
        ArtifactViewTab::All | ArtifactViewTab::Auto => show_all_files_tab(ui, state, bundle, p, actions),
    }
}

fn show_images_tab(
    ui: &mut Ui,
    state: &mut AppState,
    images: &[&ArtifactFileEntry],
    p: Palette,
    actions: &mut Vec<UiAction>,
) {
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.artifact_search)
                .hint_text("筛选截图名…")
                .desired_width(220.0),
        );
        ui.add_space(6.0);
        let sort_lbl = if state.artifact_images_reverse {
            "倒序（最新在前）"
        } else {
            "正序"
        };
        if filter_pill(ui, p, sort_lbl, state.artifact_images_reverse).clicked() {
            state.artifact_images_reverse = !state.artifact_images_reverse;
        }
        ui.add_space(8.0);
        ui.label(
            RichText::new("点击任意截图可全屏缩放 / 键盘左右切换 / 双图对比")
                .size(12.0)
                .color(p.dim),
        );
    });
    ui.add_space(12.0);

    let q = state.artifact_search.trim().to_lowercase();
    let mut visible: Vec<&ArtifactFileEntry> = images
        .iter()
        .copied()
        .filter(|img| {
            q.is_empty()
                || img.name.to_lowercase().contains(&q)
                || img.rel_path.to_lowercase().contains(&q)
        })
        .collect();
    if state.artifact_images_reverse {
        visible.reverse();
    }

    if visible.is_empty() {
        ui.label(RichText::new("没有匹配的截图").size(13.0).color(p.dim));
        return;
    }

    let avail_w = (ui.available_width() - 12.0).max(210.0);
    let gap = 10.0_f32;
    let cols = ((avail_w + gap) / (210.0 + gap)).floor().max(1.0) as usize;
    let card_w = ((avail_w - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(160.0);
    let inner_w = (card_w - 14.0).max(140.0);
    let thumb_h = (inner_w * 9.0 / 16.0).round().clamp(90.0, 140.0);
    let card_h = thumb_h + 36.0;
    let num_rows = visible.len().div_ceil(cols);

    // 关键：将 item_spacing.y 设为 gap 并与 show_rows(card_h) 严格匹配，消除滚动漂移与底部行裁切
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = gap;
        ScrollArea::vertical()
            .id_salt("fog_artifact_images_grid")
            .auto_shrink([false, false])
            .show_rows(ui, card_h, num_rows, |ui, row_range| {
                for row_idx in row_range {
                    let start = row_idx * cols;
                    let end = (start + cols).min(visible.len());
                    let (row_rect, _) =
                        ui.allocate_exact_size(vec2(avail_w, card_h), Sense::hover());

                    for (col_i, img_entry) in visible[start..end].iter().enumerate() {
                        let idx = start + col_i;
                        let cx = row_rect.left() + col_i as f32 * (card_w + gap);
                        let card_rect = egui::Rect::from_min_size(
                            pos2(cx, row_rect.top()),
                            vec2(card_w, card_h),
                        );

                        ui.painter()
                            .rect_filled(card_rect, CornerRadius::same(R_CARD), p.surface);
                        ui.painter().rect_stroke(
                            card_rect,
                            CornerRadius::same(R_CARD),
                            Stroke::new(1.0_f32, p.hairline),
                            egui::StrokeKind::Inside,
                        );

                        let thumb_rect = egui::Rect::from_min_size(
                            pos2(card_rect.left() + 7.0, card_rect.top() + 7.0),
                            Vec2::new(inner_w, thumb_h),
                        );
                        let thumb_resp = ui.interact(
                            thumb_rect,
                            ui.id().with(("art_thumb", idx, &img_entry.rel_path)),
                            Sense::click(),
                        );
                        if thumb_resp.hovered() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }

                        if let Some(tex) = state.thumbs.get(&img_entry.path) {
                            let ts = tex.size_vec2();
                            let fit = (thumb_rect.width() / ts.x.max(1.0))
                                .min(thumb_rect.height() / ts.y.max(1.0));
                            let draw_rect =
                                egui::Rect::from_center_size(thumb_rect.center(), ts * fit);
                            ui.painter()
                                .rect_filled(thumb_rect, CornerRadius::same(R), p.rail);
                            ui.painter().image(
                                tex.id(),
                                draw_rect,
                                egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        } else {
                            if !state.thumbs.is_pending(&img_entry.path)
                                && state.thumbs.error_for(&img_entry.path).is_none()
                            {
                                state.thumbs.mark_pending(img_entry.path.clone());
                                actions.push(UiAction::RequestThumb(img_entry.path.clone()));
                            }
                            ui.painter()
                                .rect_filled(thumb_rect, CornerRadius::same(R), p.rail);
                            ui.painter().text(
                                thumb_rect.center(),
                                egui::Align2::CENTER_CENTER,
                                state
                                    .thumbs
                                    .error_for(&img_entry.path)
                                    .unwrap_or("读取中…"),
                                egui::FontId::proportional(11.5),
                                p.dim,
                            );
                        }

                        if thumb_resp
                            .on_hover_text(format!(
                                "{} ({})\n点击放大 / 双图对比",
                                img_entry.rel_path,
                                fmt_bytes(img_entry.size_bytes)
                            ))
                            .clicked()
                        {
                            let all_paths: Vec<PathBuf> =
                                visible.iter().map(|img| img.path.clone()).collect();
                            state.lightbox = Some(LightboxState::open(all_paths, idx));
                        }

                        let label_rect = egui::Rect::from_min_max(
                            pos2(card_rect.left() + 8.0, thumb_rect.bottom() + 4.0),
                            pos2(card_rect.right() - 8.0, card_rect.bottom() - 4.0),
                        );
                        ui.allocate_new_ui(
                            egui::UiBuilder::new()
                                .max_rect(label_rect)
                                .layout(Layout::left_to_right(Align::Center)),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&img_entry.name)
                                            .monospace()
                                            .size(11.0)
                                            .color(p.sub),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                    }
                }
            });
    });
}

fn show_report_tab(
    ui: &mut Ui,
    state: &mut AppState,
    bundle: &ArtifactBundle,
    p: Palette,
    actions: &mut Vec<UiAction>,
) {
    let Some(report) = &bundle.headless_report else {
        ui.label(RichText::new("当前产物包不包含 MC 无头验收报告").size(13.0).color(p.dim));
        return;
    };

    ui.horizontal(|ui| {
        status_dot(ui, if report.overall_pass { p.ok } else { p.danger }, false);
        ui.label(
            RichText::new(if report.overall_pass {
                "全部验收场景通过"
            } else {
                "存在未通过的场景或检查项"
            })
            .size(14.0)
            .color(if report.overall_pass { p.ok } else { p.danger }),
        );
        if let Some(summary_path) = &report.summary_json_path {
            ui.add_space(12.0);
            if text_button(ui, p, "阅读 hub-headless-summary.json", true).clicked() {
                open_text_preview(state, summary_path.clone(), actions);
            }
        }
    });
    ui.add_space(12.0);
    hairline_h(ui, p);

    if report.scenarios.is_empty() {
        ui.add_space(12.0);
        ui.label(
            RichText::new(format!(
                "未解析到独立场景记录，共收集 {} 张截图。",
                report.all_screenshots.len()
            ))
            .size(13.0)
            .color(p.sub),
        );
        return;
    }

    ScrollArea::vertical()
        .id_salt("fog_artifact_report_scenarios")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for (idx, sc) in report.scenarios.iter().enumerate() {
                ui.add_space(10.0);
                let row_w = ui.available_width().max(320.0);
                let row_rect = ui.allocate_exact_size(vec2(row_w, 26.0), Sense::hover()).0;
                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(row_rect)
                        .layout(Layout::left_to_right(Align::Center)),
                    |ui| {
                        status_dot(ui, if sc.passed { p.ok } else { p.danger }, false);
                        ui.add_space(4.0);
                        ui.label(RichText::new(&sc.name).size(13.5).color(p.ink));
                        ui.add_space(10.0);
                        let checks = if sc.checks_total > 0 {
                            format!("{}/{} 检查项", sc.checks_passed, sc.checks_total)
                        } else {
                            sc.status.clone()
                        };
                        ui.label(RichText::new(checks).monospace().size(12.0).color(p.sub));
                        if !sc.screenshots.is_empty() {
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(format!("{} 张截图", sc.screenshots.len()))
                                    .size(12.0)
                                    .color(p.dim),
                            );
                        }
                    },
                );
                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(row_rect)
                        .layout(Layout::right_to_left(Align::Center)),
                    |ui| {
                        ui.label(
                            RichText::new(if sc.passed { "通过" } else { "失败" })
                                .size(12.5)
                                .color(if sc.passed { p.ok } else { p.danger }),
                        );
                        if !sc.screenshots.is_empty()
                            && text_button(ui, p, "看截图", true).clicked()
                        {
                            state.lightbox = Some(LightboxState::open(sc.screenshots.clone(), 0));
                        }
                        if let Some(jp) = &sc.json_path {
                            if text_button(ui, p, "查看 JSON", true).clicked() {
                                open_text_preview(state, jp.clone(), actions);
                            }
                        }
                    },
                );

                if !sc.checks.is_empty() {
                    ui.add_space(6.0);
                    for chk in &sc.checks {
                        ui.horizontal(|ui| {
                            ui.add_space(18.0);
                            status_dot(ui, if chk.passed { p.ok } else { p.danger }, false);
                            ui.label(
                                RichText::new(&chk.name)
                                    .monospace()
                                    .size(12.0)
                                    .color(if chk.passed { p.ink } else { p.danger }),
                            );
                            if !chk.detail.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&chk.detail)
                                            .size(11.5)
                                            .color(if chk.passed { p.dim } else { p.danger }),
                                    )
                                    .truncate(),
                                );
                            }
                        });
                    }
                } else if !sc.failed_checks.is_empty() {
                    ui.add_space(4.0);
                    for fail in &sc.failed_checks {
                        ui.horizontal(|ui| {
                            ui.add_space(18.0);
                            ui.label(RichText::new(fail).size(12.0).color(p.danger));
                        });
                    }
                }
                ui.add_space(8.0);
                if idx + 1 < report.scenarios.len() {
                    hairline_h(ui, p);
                }
            }
        });
}

fn show_text_tab(
    ui: &mut Ui,
    state: &mut AppState,
    text_files: &[&ArtifactFileEntry],
    p: Palette,
    actions: &mut Vec<UiAction>,
) {
    if text_files.is_empty() {
        ui.label(RichText::new("当前产物包中没有可读文本或 JSON 文件").size(13.0).color(p.dim));
        return;
    }

    // 若尚未选定文本文件，或当前文件不属于该产物包，则自动选定最优先的 JSON/报告并加载
    let valid_sel = state
        .selected_preview_file
        .as_deref()
        .is_some_and(|sel| text_files.iter().any(|f| f.path == sel));
    if !valid_sel {
        let preferred = text_files
            .iter()
            .find(|f| f.name == "hub-headless-summary.json")
            .or_else(|| {
                text_files
                    .iter()
                    .find(|f| f.name.ends_with("-stats.json") || f.name == "hub-stats.json")
            })
            .or_else(|| text_files.first())
            .copied();
        if let Some(first) = preferred {
            request_text_preview(state, first.path.clone(), actions);
        }
    }

    let avail = ui.available_size();
    let list_w = (avail.x * 0.28).clamp(180.0, 240.0);
    let gap = 16.0;
    let total_rect = ui.allocate_exact_size(vec2(avail.x, avail.y.max(220.0)), Sense::hover()).0;

    let left_rect = egui::Rect::from_min_max(
        total_rect.min,
        pos2(total_rect.left() + list_w, total_rect.bottom()),
    );
    let div_x = left_rect.right() + gap * 0.5;
    ui.painter().line_segment(
        [pos2(div_x, total_rect.top()), pos2(div_x, total_rect.bottom())],
        Stroke::new(1.0_f32, p.hairline),
    );
    let right_rect = egui::Rect::from_min_max(
        pos2(left_rect.right() + gap, total_rect.top()),
        total_rect.max,
    );

    // 左侧文本文件列表
    let mut clicked_path: Option<PathBuf> = None;
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(left_rect)
            .layout(Layout::top_down(Align::LEFT)),
        |ui| {
            ScrollArea::vertical()
                .id_salt("fog_artifact_text_files")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (idx, file) in text_files.iter().enumerate() {
                        let selected = state.selected_preview_file.as_deref() == Some(&file.path);
                        let (rect, resp) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
                        paint_row_bg(ui, p, rect, selected, &resp);
                        if selected {
                            paint_active_bar(ui.painter(), rect, p.accent);
                        }
                        let inner = rect.shrink2(vec2(10.0, 0.0));
                        let cy = inner.center().y;
                        let top = egui::Rect::from_min_max(
                            pos2(inner.left(), cy - 15.0),
                            pos2(inner.right(), cy),
                        );
                        let bot = egui::Rect::from_min_max(
                            pos2(inner.left(), cy + 1.0),
                            pos2(inner.right(), cy + 16.0),
                        );
                        ui.allocate_new_ui(
                            egui::UiBuilder::new()
                                .max_rect(top)
                                .layout(Layout::left_to_right(Align::Center)),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&file.name)
                                            .monospace()
                                            .size(12.0)
                                            .color(if selected { p.ink } else { p.sub }),
                                    )
                                    .truncate(),
                                );
                            },
                        );
                        ui.allocate_new_ui(
                            egui::UiBuilder::new()
                                .max_rect(bot)
                                .layout(Layout::left_to_right(Align::Center)),
                            |ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "{} · {}",
                                        kind_label_zh(file.kind),
                                        fmt_bytes(file.size_bytes)
                                    ))
                                    .size(11.0)
                                    .color(p.dim),
                                );
                            },
                        );
                        if resp.clicked() {
                            clicked_path = Some(file.path.clone());
                        }
                        if idx + 1 < text_files.len() {
                            hairline_h(ui, p);
                        }
                    }
                });
        },
    );

    if let Some(path) = clicked_path {
        request_text_preview(state, path, actions);
    }

    // 右侧文本阅读器
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(right_rect)
            .layout(Layout::top_down(Align::LEFT)),
        |ui| {
            if state.text_preview_loading {
                ui.label(RichText::new("正在读取文件内容…").size(13.0).color(p.dim));
                return;
            }
            if let Some(err) = &state.text_preview_error {
                ui.label(RichText::new(format!("无法预览：{err}")).size(13.0).color(p.warn));
                return;
            }
            let Some(preview) = state.text_preview.take() else {
                ui.label(RichText::new("请选择左侧文件查看内容").size(13.0).color(p.dim));
                return;
            };

            let bar_w = ui.available_width().max(240.0);
            let bar_rect = ui.allocate_exact_size(vec2(bar_w, 28.0), Sense::hover()).0;
            ui.allocate_new_ui(
                egui::UiBuilder::new()
                    .max_rect(bar_rect)
                    .layout(Layout::left_to_right(Align::Center)),
                |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut state.text_preview_filter)
                            .hint_text("筛选行内容…")
                            .desired_width(180.0),
                    );
                    ui.add_space(8.0);
                    let mut meta = format!(
                        "{} · {} 行",
                        fmt_bytes(preview.total_bytes),
                        preview.line_count
                    );
                    if preview.is_pretty_json {
                        meta.push_str(" · JSON");
                    }
                    if preview.truncated {
                        meta.push_str(" · 已截断至 256 KB");
                    }
                    ui.label(RichText::new(meta).size(11.5).color(p.dim));
                },
            );
            ui.allocate_new_ui(
                egui::UiBuilder::new()
                    .max_rect(bar_rect)
                    .layout(Layout::right_to_left(Align::Center)),
                |ui| {
                    if text_button(ui, p, "外部打开", true).clicked() {
                        open_external(&preview.path.display().to_string());
                    }
                    if text_button(ui, p, "复制内容", true).clicked() {
                        actions.push(UiAction::CopyText {
                            label: "文件内容".to_owned(),
                            text: preview.content.clone(),
                        });
                    }
                },
            );

            ui.add_space(8.0);

            let (filtered_indices, line_ranges) = state.text_filter_cache.update(
                &preview.path,
                preview.total_bytes,
                &preview.content,
                &state.text_preview_filter,
            );

            Frame::NONE
                .fill(p.rail)
                .stroke(Stroke::new(1.0_f32, p.hairline))
                .corner_radius(CornerRadius::same(R_CARD))
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    let row_h = 19.0;
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ScrollArea::both()
                            .id_salt("fog_artifact_text_viewer_scroll")
                            .auto_shrink([false, false])
                            .show_rows(ui, row_h, filtered_indices.len(), |ui, range| {
                                for &line_no in &filtered_indices[range] {
                                    let (s, e) = line_ranges[line_no];
                                    let text = &preview.content[s..e];
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!("{:>5}", line_no + 1))
                                                .monospace()
                                                .size(11.5)
                                                .color(p.dim),
                                        );
                                        ui.add_space(6.0);
                                        ui.label(
                                            RichText::new(text)
                                                .monospace()
                                                .size(12.0)
                                                .color(preview_line_color(p, text)),
                                        );
                                    });
                                }
                            });
                    });
                });

            state.text_preview = Some(preview);
        },
    );
}

fn show_binaries_tab(
    ui: &mut Ui,
    bundle: &ArtifactBundle,
    binaries: &[&ArtifactFileEntry],
    p: Palette,
    actions: &mut Vec<UiAction>,
) {
    if binaries.is_empty() {
        ui.label(RichText::new("当前产物包没有二进制成品或归档文件").size(13.0).color(p.dim));
        return;
    }

    ScrollArea::vertical()
        .id_salt("fog_artifact_binaries_list")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for (idx, file) in binaries.iter().enumerate() {
                let row_w = ui.available_width().max(320.0);
                let rect = ui.allocate_exact_size(vec2(row_w, 48.0), Sense::hover()).0;
                let inner = rect.shrink2(vec2(6.0, 0.0));
                let action_w = 152.0;
                let size_w = 88.0;
                let kind_w = 88.0;
                let name_w = (inner.width() - action_w - size_w - kind_w - 24.0).max(120.0);

                let name_rect = egui::Rect::from_min_max(
                    inner.min,
                    pos2(inner.left() + name_w, inner.bottom()),
                );
                let kind_rect = egui::Rect::from_min_max(
                    pos2(name_rect.right() + 8.0, inner.top()),
                    pos2(name_rect.right() + 8.0 + kind_w, inner.bottom()),
                );
                let size_rect = egui::Rect::from_min_max(
                    pos2(kind_rect.right() + 8.0, inner.top()),
                    pos2(kind_rect.right() + 8.0 + size_w, inner.bottom()),
                );
                let act_rect = egui::Rect::from_min_max(
                    pos2(size_rect.right() + 8.0, inner.top()),
                    inner.max,
                );

                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(name_rect)
                        .layout(Layout::left_to_right(Align::Center)),
                    |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&file.rel_path)
                                    .monospace()
                                    .size(12.5)
                                    .color(p.ink),
                            )
                            .truncate(),
                        );
                    },
                );
                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(kind_rect)
                        .layout(Layout::left_to_right(Align::Center)),
                    |ui| {
                        ui.label(
                            RichText::new(kind_label_zh(file.kind))
                                .size(12.0)
                                .color(p.accent),
                        );
                    },
                );
                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(size_rect)
                        .layout(Layout::right_to_left(Align::Center)),
                    |ui| {
                        ui.label(
                            RichText::new(fmt_bytes(file.size_bytes))
                                .monospace()
                                .size(12.0)
                                .color(p.sub),
                        );
                    },
                );
                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(act_rect)
                        .layout(Layout::right_to_left(Align::Center)),
                    |ui| {
                        if text_button(ui, p, "打开目录", true).clicked() {
                            let dir = file.path.parent().unwrap_or(&bundle.root_dir);
                            open_external(&dir.display().to_string());
                        }
                        if text_button(ui, p, "复制路径", true).clicked() {
                            actions.push(UiAction::CopyText {
                                label: "文件路径".to_owned(),
                                text: file.path.display().to_string(),
                            });
                        }
                    },
                );

                if idx + 1 < binaries.len() {
                    hairline_h(ui, p);
                }
            }
        });
}

fn show_all_files_tab(
    ui: &mut Ui,
    state: &mut AppState,
    bundle: &ArtifactBundle,
    p: Palette,
    actions: &mut Vec<UiAction>,
) {
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.artifact_search)
                .hint_text("按文件名或路径筛选…")
                .desired_width(240.0),
        );
    });
    ui.add_space(10.0);

    let q = state.artifact_search.trim().to_lowercase();
    let files: Vec<&ArtifactFileEntry> = bundle
        .files
        .iter()
        .filter(|f| {
            q.is_empty()
                || f.name.to_lowercase().contains(&q)
                || f.rel_path.to_lowercase().contains(&q)
        })
        .collect();

    ScrollArea::vertical()
        .id_salt("fog_artifact_all_files")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for (idx, file) in files.iter().enumerate() {
                let row_w = ui.available_width().max(320.0);
                let rect = ui.allocate_exact_size(vec2(row_w, 36.0), Sense::hover()).0;
                let inner = rect.shrink2(vec2(4.0, 0.0));
                let act_w = 130.0;
                let size_w = 82.0;
                let kind_w = 78.0;
                let name_w = (inner.width() - act_w - size_w - kind_w - 24.0).max(120.0);

                let name_r = egui::Rect::from_min_max(
                    inner.min,
                    pos2(inner.left() + name_w, inner.bottom()),
                );
                let kind_r = egui::Rect::from_min_max(
                    pos2(name_r.right() + 8.0, inner.top()),
                    pos2(name_r.right() + 8.0 + kind_w, inner.bottom()),
                );
                let size_r = egui::Rect::from_min_max(
                    pos2(kind_r.right() + 8.0, inner.top()),
                    pos2(kind_r.right() + 8.0 + size_w, inner.bottom()),
                );
                let act_r = egui::Rect::from_min_max(
                    pos2(size_r.right() + 8.0, inner.top()),
                    inner.max,
                );

                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(name_r)
                        .layout(Layout::left_to_right(Align::Center)),
                    |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&file.rel_path)
                                    .monospace()
                                    .size(12.0)
                                    .color(p.ink),
                            )
                            .truncate(),
                        );
                    },
                );
                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(kind_r)
                        .layout(Layout::left_to_right(Align::Center)),
                    |ui| {
                        ui.label(
                            RichText::new(kind_label_zh(file.kind))
                                .size(11.5)
                                .color(p.dim),
                        );
                    },
                );
                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(size_r)
                        .layout(Layout::right_to_left(Align::Center)),
                    |ui| {
                        ui.label(
                            RichText::new(fmt_bytes(file.size_bytes))
                                .monospace()
                                .size(11.5)
                                .color(p.sub),
                        );
                    },
                );
                ui.allocate_new_ui(
                    egui::UiBuilder::new()
                        .max_rect(act_r)
                        .layout(Layout::right_to_left(Align::Center)),
                    |ui| {
                        if text_button(ui, p, "复制", true).clicked() {
                            actions.push(UiAction::CopyText {
                                label: "文件路径".to_owned(),
                                text: file.path.display().to_string(),
                            });
                        }
                        if file.kind == ArtifactFileKind::Image
                            && text_button(ui, p, "看图", true).clicked()
                        {
                            state.lightbox = Some(LightboxState::open(vec![file.path.clone()], 0));
                        } else if file.kind.is_text_readable()
                            && text_button(ui, p, "阅读", true).clicked()
                        {
                            open_text_preview(state, file.path.clone(), actions);
                        }
                    },
                );

                if idx + 1 < files.len() {
                    hairline_h(ui, p);
                }
            }
        });
}

fn open_text_preview(state: &mut AppState, path: PathBuf, actions: &mut Vec<UiAction>) {
    state.artifact_view_tab = ArtifactViewTab::Text;
    request_text_preview(state, path, actions);
}

fn request_text_preview(state: &mut AppState, path: PathBuf, actions: &mut Vec<UiAction>) {
    state.selected_preview_file = Some(path.clone());
    state.text_preview = None;
    state.text_preview_error = None;
    state.text_preview_loading = true;
    state.text_preview_filter.clear();
    actions.push(UiAction::LoadTextPreview {
        path,
        max_bytes: TEXT_PREVIEW_CAP,
    });
}

fn resolve_view_tab(
    requested: ArtifactViewTab,
    has_images: bool,
    has_report: bool,
    has_text: bool,
    has_binaries: bool,
) -> ArtifactViewTab {
    match requested {
        ArtifactViewTab::Images if has_images => ArtifactViewTab::Images,
        ArtifactViewTab::Report if has_report => ArtifactViewTab::Report,
        ArtifactViewTab::Text if has_text => ArtifactViewTab::Text,
        ArtifactViewTab::Binaries if has_binaries => ArtifactViewTab::Binaries,
        ArtifactViewTab::All => ArtifactViewTab::All,
        _ => {
            if has_images {
                ArtifactViewTab::Images
            } else if has_report {
                ArtifactViewTab::Report
            } else if has_binaries {
                ArtifactViewTab::Binaries
            } else if has_text {
                ArtifactViewTab::Text
            } else {
                ArtifactViewTab::All
            }
        }
    }
}

fn view_tab_btn(ui: &mut Ui, p: Palette, label: &str, active: bool, mut on_click: impl FnMut()) {
    let resp = ui.add(
        egui::Label::new(
            RichText::new(label)
                .size(13.0)
                .color(if active { p.ink } else { p.dim }),
        )
        .sense(Sense::click()),
    );
    if active {
        let r = resp.rect;
        ui.painter().line_segment(
            [pos2(r.left(), r.bottom() + 4.0), pos2(r.right(), r.bottom() + 4.0)],
            Stroke::new(2.0_f32, p.accent),
        );
    }
    if resp.clicked() {
        on_click();
    }
}

fn filter_pill(ui: &mut Ui, p: Palette, label: &str, active: bool) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        egui::FontId::proportional(11.5),
        if active { p.ink } else { p.sub },
    );
    let size = vec2(galley.size().x + 16.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if active {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(R), p.wash);
    } else if resp.hovered() {
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(R),
            Palette::tint(p.wash, 0.55),
        );
    }
    ui.painter().galley(
        pos2(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        Color32::WHITE,
    );
    resp
}

pub fn bundle_compact_badge(bundle: &ArtifactBundle) -> String {
    if !bundle.exists {
        return "已移除".to_owned();
    }
    if bundle.image_count > 0 {
        format!("{} 图", bundle.image_count)
    } else if bundle.binary_count > 0 {
        format!("{} 成品", bundle.binary_count)
    } else {
        format!("{} 文件", bundle.total_files)
    }
}

fn bundle_short_meta(bundle: &ArtifactBundle) -> String {
    let mut parts = Vec::new();
    if bundle.run_id > 0 {
        parts.push(format!("#{}", bundle.run_id));
    }
    if !bundle.exists {
        parts.push("目录已移除".to_owned());
        return parts.join(" · ");
    }
    if bundle.image_count > 0 {
        parts.push(format!("{} 图", bundle.image_count));
    }
    let summary = bundle
        .headless_summary
        .as_ref()
        .cloned()
        .or_else(|| bundle.headless_report.as_ref().map(HeadlessReport::summary));
    if let Some(summary) = summary {
        let verdict = if summary.overall_pass { "PASS" } else { "FAIL" };
        if summary.checks_total > 0 {
            parts.push(format!(
                "{}/{} {verdict}",
                summary.checks_passed, summary.checks_total
            ));
        } else if summary.scenarios_total > 0 {
            parts.push(format!(
                "{}/{} {verdict}",
                summary.scenarios_passed, summary.scenarios_total
            ));
        } else {
            parts.push(verdict.to_owned());
        }
    } else if bundle.binary_count > 0 {
        parts.push(format!("{} 成品", bundle.binary_count));
    } else {
        parts.push(format!("{} 文件", bundle.total_files));
    }
    if let Some(cm) = &bundle.cache_metric {
        parts.push(cm.summary_label.clone());
    }
    parts.join(" · ")
}

fn bundle_status_color(bundle: &ArtifactBundle, p: Palette) -> Color32 {
    if !bundle.exists {
        p.warn
    } else if let Some(pass) = bundle
        .headless_summary
        .as_ref()
        .map(|s| s.overall_pass)
        .or_else(|| bundle.headless_report.as_ref().map(|r| r.overall_pass))
    {
        if pass {
            p.ok
        } else {
            p.danger
        }
    } else {
        p.accent
    }
}

fn source_label(src: &str) -> &'static str {
    match src {
        "cli" => "来自 Agent",
        "ui" => "桌面拉取",
        _ => "本地登记",
    }
}

fn kind_label_zh(kind: ArtifactFileKind) -> &'static str {
    match kind {
        ArtifactFileKind::Image => "图片",
        ArtifactFileKind::ReportJson => "JSON 报告",
        ArtifactFileKind::ModJar => "Mod JAR",
        ArtifactFileKind::Firmware => "固件",
        ArtifactFileKind::Binary => "可执行文件",
        ArtifactFileKind::Archive => "归档包",
        ArtifactFileKind::Log => "日志",
        ArtifactFileKind::Text => "文本",
        ArtifactFileKind::Other => "文件",
    }
}

fn preview_line_color(p: Palette, line: &str) -> Color32 {
    let low = line.to_lowercase();
    let has_nonzero_fail = low.contains("failed")
        && !low.contains("\"failed\": 0")
        && !low.contains("0 failed")
        && !low.contains("failed: 0");
    if low.contains("\"passed\": false")
        || low.contains("\"status\": \"fail")
        || low.contains("error:")
        || low.contains("##[error]")
        || has_nonzero_fail
    {
        p.danger
    } else if low.contains("\"passed\": true")
        || low.contains("\"status\": \"pass")
        || low.contains("\"result\": \"pass")
        || low.contains("successful")
        || low.contains("from-cache")
    {
        p.ok
    } else if low.contains("warning") {
        p.warn
    } else {
        p.sub
    }
}

pub fn has_local_artifacts_for(state: &AppState, project_path: &Path) -> Option<String> {
    let bundle = state.latest_bundle_for_project(project_path)?;
    bundle.exists.then(|| bundle_compact_badge(bundle))
}

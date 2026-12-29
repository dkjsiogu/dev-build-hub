//! 项目页（雾蓝克制主从结构）：
//! 左侧静谧列表（260px，无卡片边框，1px 细线分隔，选中填 `wash` + 2.5px 雾蓝竖条）|
//! 1px 竖向细线 | 右侧通透详情与一键操作画布。

use crate::actions::UiAction;
use crate::state::{AppState, InspectorTab};
use crate::theme::Palette;
use crate::views::inspector::show_inspector;
use crate::views::ops::{ecosystem_label, run_status_style};
use crate::widgets::{
    hairline_h, paint_active_bar, paint_row_bg, primary_button, secondary_button, status_dot,
    text_button, Icon,
};
use egui::{Align, Layout, RichText, ScrollArea, Sense, Stroke, Ui, pos2, vec2};
use stratos_core::model::RunStatus;

pub fn show_fleet_page(ui: &mut Ui, state: &mut AppState, p: Palette, actions: &mut Vec<UiAction>) {
    if state.projects.is_empty() {
        ui.add_space(48.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("还没有托管项目").size(22.0).color(p.ink));
            ui.add_space(8.0);
            ui.label(
                RichText::new("选择一个工作区目录即可持续自动发现新仓库，或直接把文件夹拖进窗口。")
                    .size(13.5)
                    .color(p.sub),
            );
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                let pad = ((ui.available_width() - 280.0) * 0.5).max(0.0);
                ui.add_space(pad);
                if primary_button(ui, p, Some(Icon::Search), "跟踪工作区目录", true).clicked() {
                    actions.push(UiAction::PickDirectory { scan: true });
                }
                if secondary_button(ui, p, Some(Icon::Plus), "添加单个项目", true).clicked() {
                    actions.push(UiAction::PickDirectory { scan: false });
                }
            });
        });
        return;
    }

    let avail = ui.available_size();
    let list_w = (avail.x * 0.27).clamp(220.0, 290.0);
    let detail_w = (avail.x - list_w - 37.0).max(360.0);

    ui.horizontal_top(|ui| {
        // Left: Clean quiet project list (no outer box!)
        ui.allocate_ui_with_layout(
            vec2(list_w, avail.y),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("项目").size(22.0).color(p.ink));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if text_button(ui, p, "+ 添加", true).clicked() {
                            actions.push(UiAction::PickDirectory { scan: false });
                        }
                        if text_button(ui, p, "跟踪", true).clicked() {
                            actions.push(UiAction::PickDirectory { scan: true });
                        }
                    });
                });
                ui.add_space(10.0);

                ui.add(
                    egui::TextEdit::singleline(&mut state.search)
                        .hint_text("筛选项目…")
                        .desired_width(list_w),
                );
                ui.add_space(10.0);

                let q = state.search.trim().to_lowercase();
                let pinned_paths: std::collections::HashSet<&std::path::Path> = state
                    .config
                    .projects
                    .iter()
                    .filter(|e| e.pinned)
                    .map(|e| e.path.as_path())
                    .collect();
                let mut filtered_indices: Vec<usize> = state
                    .projects
                    .iter()
                    .enumerate()
                    .filter(|(_, pr)| {
                        q.is_empty()
                            || pr.name.to_lowercase().contains(&q)
                            || pr.toolchain.summary.to_lowercase().contains(&q)
                            || pr
                                .git
                                .remote_slug
                                .as_deref()
                                .unwrap_or("")
                                .to_lowercase()
                                .contains(&q)
                    })
                    .map(|(idx, _)| idx)
                    .collect();
                filtered_indices.sort_by_key(|&idx| {
                    !pinned_paths.contains(state.projects[idx].path.as_path())
                });

                let mut pick: Option<std::path::PathBuf> = None;

                ScrollArea::vertical()
                    .id_salt("fog_projects_sidebar")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (pos, &idx) in filtered_indices.iter().enumerate() {
                            let proj = &state.projects[idx];
                            let is_pinned = pinned_paths.contains(proj.path.as_path());
                            let selected = state.selected_project.as_ref() == Some(&proj.path);
                            let is_agent_active = state
                                .agent_active_ops
                                .iter()
                                .any(|op| op.project_path == proj.path);
                            let last_run = proj.recent_runs.first();
                            let is_running = is_agent_active
                                || last_run.is_some_and(|r| {
                                    matches!(r.status, RunStatus::InProgress | RunStatus::Queued)
                                });

                            let dot_col = if is_running {
                                p.accent
                            } else if let Some(run) = last_run {
                                run_status_style(p, run.status).0
                            } else if proj.is_onboarded {
                                p.dot
                            } else {
                                p.warn
                            };

                            let (rect, resp) =
                                ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
                            paint_row_bg(ui, p, rect, selected, &resp);
                            if selected {
                                paint_active_bar(ui.painter(), rect, p.accent);
                            }

                            let inner = rect.shrink2(vec2(12.0, 8.0));
                            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(inner), |ui| {
                                ui.horizontal(|ui| {
                                    status_dot(ui, dot_col, is_running);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&proj.name)
                                                .size(14.0)
                                                .color(if selected { p.ink } else { p.sub }),
                                        )
                                        .truncate(),
                                    );
                                    if is_pinned {
                                        ui.add_space(2.0);
                                        ui.label(RichText::new("置顶").size(10.5).color(p.dim));
                                    }
                                });
                                let mut sub = ecosystem_label(proj.ecosystem).to_owned();
                                if let Some(br) = &proj.git.branch {
                                    sub.push_str(" · ");
                                    sub.push_str(br);
                                }
                                ui.label(RichText::new(sub).size(12.0).color(p.dim));
                            });

                            if resp.clicked() {
                                pick = Some(proj.path.clone());
                            }
                            if pos + 1 < filtered_indices.len() {
                                hairline_h(ui, p);
                            }
                        }
                    });

                if let Some(path) = pick {
                    state.select_project(path);
                    if state.inspector_tab == InspectorTab::Runs {
                        let preload = state.selected_snapshot().and_then(|snap| {
                            snap.git
                                .remote_slug
                                .clone()
                                .zip(snap.recent_runs.first().map(|r| r.id))
                        });
                        if let Some((slug, run_id)) = preload {
                            state.selected_run_id = Some(run_id);
                            state.run_detail_loading = true;
                            actions.push(UiAction::LoadRunDetail {
                                slug,
                                run_id,
                                include_logs: true,
                            });
                        }
                    }
                }
            },
        );

        ui.add_space(18.0);
        // 1px vertical hairline separating list and detail canvas
        let (sep, _) = ui.allocate_exact_size(vec2(1.0, avail.y), Sense::hover());
        ui.painter().line_segment(
            [pos2(sep.center().x, sep.top()), pos2(sep.center().x, sep.bottom())],
            Stroke::new(1.0_f32, p.hairline),
        );
        ui.add_space(18.0);

        // Right: Open matte detail canvas
        ui.allocate_ui_with_layout(
            vec2(detail_w, avail.y),
            Layout::top_down(Align::LEFT),
            |ui| {
                show_inspector(ui, state, p, actions);
            },
        );
    });
}

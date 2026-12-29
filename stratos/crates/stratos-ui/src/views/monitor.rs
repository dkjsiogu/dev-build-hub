//! 总览页（雾蓝克制风格）：
//! 一屏看完：顶部状态与三层状态圆环 → 中部全宽项目接入与运行状态路由表（步骤 / 耗时 / 产物 / R2 命中率）→ 底部内联 R2 存储分布。

use crate::actions::UiAction;
use crate::rings::{route_flow_line, show_status_ring, RepoDotState, RingData, RingLayer};
use crate::state::{AppState, InspectorTab, NavSection};
use crate::theme::Palette;
use crate::views::ops::{ecosystem_label, run_status_style};
use crate::widgets::{
    fmt_age, fmt_bytes, fmt_duration, hairline_h, paint_row_bg, primary_button, secondary_button,
    status_dot, text_button, thin_segmented_bar, BarSegment, Icon,
};
use chrono::Local;
use egui::{Align, Layout, RichText, ScrollArea, Sense, Ui, pos2, vec2};
use std::time::Duration;
use stratos_core::{
    activity::{ActiveAgentOp, AgentEvent},
    model::{ProjectSnapshot, RepoVisibility, RunStatus, SecretState},
};

pub fn show_monitor(ui: &mut Ui, state: &mut AppState, p: Palette, actions: &mut Vec<UiAction>) {
    let active_agent_count = state.agent_active_ops.len();
    let active_gui_count = state.live_ops.iter().filter(|o| o.active).count();
    let total_active = active_agent_count + active_gui_count;

    // 仅在真正有云端任务运行时每秒跳动计时器；空闲零重绘（0% CPU）
    if total_active > 0 {
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }

    let total_projects = state.projects.len();
    let onboarded = state.projects.iter().filter(|pr| pr.is_onboarded).count();
    let failing = state
        .projects
        .iter()
        .filter(|pr| {
            pr.recent_runs
                .first()
                .is_some_and(|r| r.status == RunStatus::Failure)
        })
        .count();

    let latest_cache = state
        .latest_run_details
        .values()
        .filter_map(|d| Some((d.summary.created_at, d.extracted_cache.as_ref()?.summary_label.as_str())))
        .max_by_key(|(ts, _)| *ts)
        .map(|(_, label)| label.to_owned())
        .or_else(|| {
            state
                .projects
                .iter()
                .filter_map(|pr| pr.recent_runs.first())
                .filter_map(|r| Some((r.created_at, r.cache_metric.as_ref()?.summary_label.as_str())))
                .max_by_key(|(ts, _)| *ts)
                .map(|(_, label)| label.to_owned())
        })
        .or_else(|| {
            state
                .agent_events
                .iter()
                .find_map(|ev| ev.cache_summary.clone())
        });

    let (r2_frac, r2_short) = if let Some(r2) = &state.r2_report {
        (
            (r2.used_pct / 100.0) as f32,
            format!(
                "{} / {}（{:.1}%）",
                fmt_bytes(r2.total_bytes),
                fmt_bytes(r2.quota_bytes),
                r2.used_pct
            ),
        )
    } else {
        (0.0, "正在读取".to_owned())
    };

    let repo_dots: Vec<RepoDotState> = state
        .projects
        .iter()
        .map(|pr| {
            let is_active = state
                .agent_active_ops
                .iter()
                .any(|op| op.project_path == pr.path)
                || state
                    .live_ops
                    .iter()
                    .any(|op| op.active && op.project_path == pr.path)
                || pr
                    .recent_runs
                    .first()
                    .is_some_and(|r| matches!(r.status, RunStatus::InProgress | RunStatus::Queued));
            if is_active {
                RepoDotState::Active
            } else if pr
                .recent_runs
                .first()
                .is_some_and(|r| r.status == RunStatus::Failure)
            {
                RepoDotState::Failed
            } else if pr.is_onboarded
                && pr
                    .recent_runs
                    .first()
                    .is_some_and(|r| r.status == RunStatus::Success)
            {
                RepoDotState::Ok
            } else {
                RepoDotState::Idle
            }
        })
        .collect();

    let ring_data = RingData {
        active_ops: total_active,
        r2_fraction: r2_frac,
        r2_label: r2_short.clone(),
        repos: repo_dots,
        core_label: if total_active > 0 {
            format!("{total_active} 项云端任务运行中")
        } else if failing > 0 {
            format!("{failing} 个项目最近一次失败")
        } else {
            "全部空闲 · 自动同步 Agent 状态".to_owned()
        },
        fleet_label: format!("{total_projects} 个项目 · {onboarded} 个已接入"),
    };

    // ------------------------------------------------------------------
    // 1. 顶部安静状态头（精确像素 Rect：左文字贴左，三层圆环稳固锚定在最右端）
    // ------------------------------------------------------------------
    let hero_w = ui.available_width();
    let hero_h = 134.0;
    let ring_size = 128.0;
    let (hero_rect, _) = ui.allocate_exact_size(vec2(hero_w, hero_h), Sense::hover());

    let left_rect = egui::Rect::from_min_max(
        hero_rect.min,
        pos2((hero_rect.right() - ring_size - 24.0).max(hero_rect.left() + 260.0), hero_rect.bottom()),
    );
    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(left_rect), |ui| {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            status_dot(
                ui,
                if total_active > 0 {
                    p.accent
                } else if failing > 0 {
                    p.danger
                } else {
                    p.ok
                },
                total_active > 0,
            );
            let sync_text = state
                .last_sync_at
                .map(|ts| {
                    format!(
                        "实时同步 · {}",
                        ts.with_timezone(&Local).format("%H:%M:%S")
                    )
                })
                .unwrap_or_else(|| "实时同步中".to_owned());
            ui.label(RichText::new(sync_text).size(12.5).color(p.dim));
        });

        ui.add_space(4.0);

        let (headline, headline_col) = if total_active > 0 {
            (format!("{total_active} 项任务运行中"), p.accent)
        } else if failing > 0 {
            (format!("{failing} 个项目需要关注"), p.danger)
        } else if total_projects == 0 {
            ("等待发现项目".to_owned(), p.ink)
        } else {
            ("一切就绪".to_owned(), p.ink)
        };
        ui.label(RichText::new(headline).size(32.0).color(headline_col));

        ui.add_space(6.0);

        let mut parts = vec![format!("{total_projects} 个项目"), format!("{onboarded} 已接入")];
        if let Some(cache) = &latest_cache {
            parts.push(format!("最近命中 {cache}"));
        }
        ui.label(RichText::new(parts.join("  ·  ")).size(13.5).color(p.sub));

        ui.add_space(10.0);

        ui.horizontal(|ui| {
            if total_projects == 0 {
                if primary_button(ui, p, Some(Icon::Search), "跟踪工作区目录", true).clicked() {
                    actions.push(UiAction::PickDirectory { scan: true });
                }
                if secondary_button(ui, p, Some(Icon::Plus), "添加项目", true).clicked() {
                    actions.push(UiAction::PickDirectory { scan: false });
                }
            } else {
                let busy = state.fleet_loading || state.r2_loading;
                if secondary_button(
                    ui,
                    p,
                    Some(Icon::Refresh),
                    if busy { "同步中" } else { "刷新" },
                    !busy,
                )
                .clicked()
                {
                    actions.push(UiAction::RefreshAll);
                }
                if text_button(ui, p, "跟踪目录", true).clicked() {
                    actions.push(UiAction::PickDirectory { scan: true });
                }
                if text_button(ui, p, "添加项目", true).clicked() {
                    actions.push(UiAction::PickDirectory { scan: false });
                }
            }
        });
    });

    let ring_rect = egui::Rect::from_center_size(
        pos2(hero_rect.right() - ring_size * 0.5 - 4.0, hero_rect.center().y),
        vec2(ring_size, ring_size),
    );
    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(ring_rect), |ui| {
        if let Some(layer) = show_status_ring(ui, p, &ring_data, ring_size) {
            match layer {
                RingLayer::Core => actions.push(UiAction::RefreshAll),
                RingLayer::Storage => state.nav = NavSection::Radar,
                RingLayer::Fleet => state.nav = NavSection::Fleet,
            }
        }
    });

    ui.add_space(14.0);
    hairline_h(ui, p);
    ui.add_space(14.0);

    // ------------------------------------------------------------------
    // 2. 主区：全宽项目接入与运行状态路由表 + 底部内联 R2 存储分布
    // ------------------------------------------------------------------
    enum OverviewJump {
        Run {
            path: std::path::PathBuf,
            run_id: Option<u64>,
            slug: Option<String>,
        },
        Artifacts(std::path::PathBuf),
    }
    let mut jump: Option<OverviewJump> = None;
    let storage_reserve_h = 112.0;
    let table_h = (ui.available_height() - storage_reserve_h - 24.0).max(180.0);

    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), table_h),
        Layout::top_down(Align::LEFT),
        |ui| {
            let mut raw_jump = None;
            show_project_status_table(ui, state, p, &mut raw_jump);
            if let Some((path, run_id, slug, to_artifacts)) = raw_jump {
                jump = Some(if to_artifacts {
                    OverviewJump::Artifacts(path)
                } else {
                    OverviewJump::Run { path, run_id, slug }
                });
            }
        },
    );

    ui.add_space(12.0);
    hairline_h(ui, p);
    ui.add_space(12.0);

    // ------------------------------------------------------------------
    // 3. 底部内联存储区（一屏看全 R2 10 GB 红线与四前缀分布）
    // ------------------------------------------------------------------
    show_inline_storage_strip(ui, state, p, actions);

    match jump {
        Some(OverviewJump::Artifacts(path)) => {
            state.jump_to_project_artifacts(path);
        }
        Some(OverviewJump::Run { path, run_id, slug }) => {
            state.select_project(path);
            state.nav = NavSection::Fleet;
            if let (Some(id), Some(s)) = (run_id, slug) {
                state.selected_run_id = Some(id);
                state.inspector_tab = InspectorTab::Runs;
                state.run_detail_loading = true;
                actions.push(UiAction::LoadRunDetail {
                    slug: s,
                    run_id: id,
                    include_logs: true,
                });
            }
        }
        None => {}
    }
}

/// 全宽项目状态路由表：精确像素列网格，零挤压错位。
fn show_project_status_table(
    ui: &mut Ui,
    state: &AppState,
    p: Palette,
    jump: &mut Option<(std::path::PathBuf, Option<u64>, Option<String>, bool)>,
) {
    let w = ui.available_width().max(560.0);
    let (hdr_rect, _) = ui.allocate_exact_size(vec2(w, 24.0), Sense::hover());
    let grid = ColumnGrid::new(hdr_rect.shrink2(vec2(12.0, 0.0)));

    paint_hdr(ui, grid.project, "项目", Align::LEFT, p);
    paint_hdr(ui, grid.access, "接入状态", Align::LEFT, p);
    paint_hdr(ui, grid.route, "实时步骤 / 运行", Align::LEFT, p);
    paint_hdr(ui, grid.duration, "耗时", Align::RIGHT, p);
    paint_hdr(ui, grid.artifacts, "产物", Align::RIGHT, p);
    paint_hdr(ui, grid.cache, "R2 缓存命中", Align::RIGHT, p);
    paint_hdr(ui, grid.status, "状态", Align::RIGHT, p);

    ui.add_space(4.0);
    hairline_h(ui, p);

    if state.projects.is_empty() {
        ui.add_space(28.0);
        ui.label(
            RichText::new("暂无项目。任意终端里的 AI Agent 调用 stratos 后会自动出现在此表中。")
                .size(13.0)
                .color(p.dim),
        );
        return;
    }

    // 按「运行中优先 → 已置顶 → 最近云端/拉取活跃时间倒序 → 名称」排序
    let pinned_paths: std::collections::HashSet<&std::path::Path> = state
        .config
        .projects
        .iter()
        .filter(|e| e.pinned)
        .map(|e| e.path.as_path())
        .collect();
    let mut order: Vec<usize> = (0..state.projects.len()).collect();
    order.sort_by(|&a, &b| {
        let pa = &state.projects[a];
        let pb = &state.projects[b];
        let running = |pr: &ProjectSnapshot| {
            state.agent_active_ops.iter().any(|op| op.project_path == pr.path)
                || state.live_ops.iter().any(|op| op.active && op.project_path == pr.path)
                || pr
                    .recent_runs
                    .first()
                    .is_some_and(|r| matches!(r.status, RunStatus::InProgress | RunStatus::Queued))
        };
        let last_ts = |pr: &ProjectSnapshot| {
            let run_ts = pr.recent_runs.first().and_then(|r| r.created_at);
            let bundle_ts = state.latest_bundle_for_project(&pr.path).map(|b| b.pulled_at);
            let ev_ts = state
                .agent_events
                .iter()
                .find(|ev| ev.project_path.as_ref() == Some(&pr.path))
                .map(|ev| ev.timestamp);
            [run_ts, bundle_ts, ev_ts].into_iter().flatten().max()
        };
        running(pb)
            .cmp(&running(pa))
            .then_with(|| pinned_paths.contains(pb.path.as_path()).cmp(&pinned_paths.contains(pa.path.as_path())))
            .then_with(|| last_ts(pb).cmp(&last_ts(pa)))
            .then_with(|| pa.name.to_lowercase().cmp(&pb.name.to_lowercase()))
    });

    ScrollArea::vertical()
        .id_salt("fog_overview_table")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for (pos, &idx) in order.iter().enumerate() {
                let proj = &state.projects[idx];
                let active_agent = state
                    .agent_active_ops
                    .iter()
                    .find(|op| op.project_path == proj.path);
                let active_gui = state
                    .live_ops
                    .iter()
                    .find(|op| op.active && op.project_path == proj.path);
                let latest_ev = state
                    .agent_events
                    .iter()
                    .find(|ev| ev.project_path.as_ref() == Some(&proj.path));

                let gui_live = active_gui.map(|o| {
                    let step = o
                        .detail
                        .as_ref()
                        .and_then(|d| {
                            d.jobs.iter().find_map(|j| {
                                j.steps
                                    .iter()
                                    .find(|s| s.status == RunStatus::InProgress)
                                    .map(|s| s.name.as_str())
                            })
                        })
                        .unwrap_or(&o.note);
                    (o.workflow.as_str(), step, o.started_at.elapsed().as_secs())
                });

                let (row_resp, art_clicked) = show_table_row(
                    ui,
                    state,
                    proj,
                    active_agent,
                    gui_live,
                    latest_ev,
                    p,
                );
                if art_clicked {
                    *jump = Some((proj.path.clone(), None, None, true));
                } else if row_resp.clicked() {
                    let run_id = active_agent
                        .and_then(|op| op.run_id)
                        .or_else(|| proj.recent_runs.first().map(|r| r.id));
                    *jump = Some((proj.path.clone(), run_id, proj.git.remote_slug.clone(), false));
                }

                if pos + 1 < order.len() {
                    hairline_h(ui, p);
                }
            }
        });
}

struct ColumnGrid {
    project: egui::Rect,
    access: egui::Rect,
    route: egui::Rect,
    duration: egui::Rect,
    artifacts: egui::Rect,
    cache: egui::Rect,
    status: egui::Rect,
}

impl ColumnGrid {
    fn new(row: egui::Rect) -> Self {
        let gap = 14.0;
        let w = row.width().max(520.0);
        let status_w = 60.0;
        let cache_w = (w * 0.16).clamp(124.0, 180.0);
        let artifacts_w = 76.0;
        let duration_w = 72.0;
        let access_w = (w * 0.13).clamp(100.0, 145.0);
        let rem = (w - status_w - cache_w - artifacts_w - duration_w - access_w - gap * 6.0).max(220.0);
        let project_w = (rem * 0.42).clamp(150.0, 250.0);
        let route_w = (rem - project_w).max(120.0);

        let mut x = row.left();
        let mut take = |cw: f32| {
            let r = egui::Rect::from_min_max(pos2(x, row.top()), pos2(x + cw, row.bottom()));
            x += cw + gap;
            r
        };

        Self {
            project: take(project_w),
            access: take(access_w),
            route: take(route_w),
            duration: take(duration_w),
            artifacts: take(artifacts_w),
            cache: take(cache_w),
            status: take(status_w),
        }
    }
}

fn paint_hdr(ui: &mut Ui, rect: egui::Rect, text: &str, align: Align, p: Palette) {
    let layout = if align == Align::RIGHT {
        Layout::right_to_left(Align::Center)
    } else {
        Layout::left_to_right(Align::Center)
    };
    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(rect).layout(layout), |ui| {
        ui.label(RichText::new(text).size(12.0).color(p.dim));
    });
}

fn two_line_rects(cell: egui::Rect) -> (egui::Rect, egui::Rect) {
    let cy = cell.center().y;
    let top = egui::Rect::from_min_max(pos2(cell.left(), cy - 17.5), pos2(cell.right(), cy - 0.5));
    let bot = egui::Rect::from_min_max(pos2(cell.left(), cy + 1.5), pos2(cell.right(), cy + 18.5));
    (top, bot)
}

fn summarize_steps(detail: &stratos_core::model::RunDetail) -> (usize, usize, Option<&str>, Option<&str>) {
    let mut total = 0usize;
    let mut done = 0usize;
    let mut running: Option<&str> = None;
    let mut failed: Option<&str> = None;
    for job in &detail.jobs {
        for step in &job.steps {
            total += 1;
            if step.status.is_finished() {
                done += 1;
            }
            if step.status == RunStatus::InProgress && running.is_none() {
                running = Some(step.name.as_str());
            }
            if step.status == RunStatus::Failure && failed.is_none() {
                failed = Some(step.name.as_str());
            }
        }
    }
    (done, total, running, failed)
}

fn show_table_row(
    ui: &mut Ui,
    state: &AppState,
    proj: &ProjectSnapshot,
    active_agent: Option<&ActiveAgentOp>,
    active_gui: Option<(&str, &str, u64)>,
    latest_ev: Option<&AgentEvent>,
    p: Palette,
) -> (egui::Response, bool) {
    let last_run = proj.recent_runs.first();
    let latest_detail = state.latest_run_details.get(&proj.path).filter(|d| {
        last_run.is_some_and(|r| r.id == d.summary.id)
    });
    let is_running = active_agent.is_some()
        || active_gui.is_some()
        || last_run.is_some_and(|r| matches!(r.status, RunStatus::InProgress | RunStatus::Queued));

    let (dot_col, status_word) = if active_agent.is_some() || active_gui.is_some() {
        (p.accent, "运行中")
    } else if let Some(run) = last_run {
        run_status_style(p, run.status)
    } else if state.fleet_loading && proj.git.remote_slug.is_some() {
        (p.dim, "同步中")
    } else if proj.is_onboarded {
        (p.dot, "待触发")
    } else {
        (p.warn, "未接入")
    };

    let row_w = ui.available_width().max(560.0);
    let row_h = 56.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(row_w, row_h), Sense::click());
    paint_row_bg(ui, p, rect, false, &resp);

    if active_agent.is_some() || active_gui.is_some() {
        let bar = egui::Rect::from_center_size(
            pos2(rect.left() + 3.0, rect.center().y),
            vec2(2.5, 26.0),
        );
        ui.painter().rect_filled(bar, 2.0, p.accent);
    }

    let grid = ColumnGrid::new(rect.shrink2(vec2(12.0, 0.0)));

    // 1. 项目名 + 分支 / 可见性（精确双基线居中，永不压底线）
    let (proj_top, proj_bot) = two_line_rects(grid.project);
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(proj_top)
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            status_dot(ui, dot_col, is_running);
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(RichText::new(&proj.name).size(14.5).color(p.ink))
                    .truncate(),
            );
            if state.is_project_pinned(&proj.path) {
                ui.add_space(4.0);
                ui.label(RichText::new("置顶").size(10.5).color(p.dim));
            }
        },
    );
    let mut sub = Vec::new();
    if let Some(br) = &proj.git.branch {
        sub.push(br.clone());
    }
    match proj.visibility {
        RepoVisibility::Public => sub.push("公开".to_owned()),
        RepoVisibility::Private => sub.push("私有".to_owned()),
        RepoVisibility::Unknown => {}
    }
    let proj_bot_indented = egui::Rect::from_min_max(
        pos2(proj_bot.left() + 18.0, proj_bot.top()),
        proj_bot.max,
    );
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(proj_bot_indented)
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            ui.add(
                egui::Label::new(RichText::new(sub.join(" · ")).size(12.0).color(p.dim))
                    .truncate(),
            );
        },
    );

    // 2. 接入状态 + 生态（与列 1 共享完全一致的上下基线）
    let (acc_top, acc_bot) = two_line_rects(grid.access);
    let (acc_txt, acc_col) = if proj.is_onboarded {
        ("已接入", p.ok)
    } else if proj.has_custom_pipeline {
        ("已有 CI", p.sub)
    } else {
        ("未接入", p.warn)
    };
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(acc_top)
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            ui.label(RichText::new(acc_txt).size(13.0).color(acc_col));
        },
    );
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(acc_bot)
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(ecosystem_label(proj.ecosystem))
                        .size(12.0)
                        .color(p.dim),
                )
                .truncate(),
            );
        },
    );

    // 3. 路由流向线（正中）+ 实时步骤 / 最近运行（与列 1/2 基线对齐）
    let wire_w = (grid.route.width() * 0.18).clamp(36.0, 56.0);
    let wire_rect = egui::Rect::from_min_max(
        grid.route.min,
        pos2(grid.route.left() + wire_w, grid.route.bottom()),
    );
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(wire_rect)
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            route_flow_line(ui, p, wire_w, is_running, proj.is_onboarded);
        },
    );

    let route_text_rect = egui::Rect::from_min_max(
        pos2(grid.route.left() + wire_w + 12.0, grid.route.top()),
        grid.route.max,
    );
    let (route_line1, route_col1, route_line2): (String, egui::Color32, String) =
        if let Some(op) = active_agent {
            let step = op.step.as_deref().unwrap_or(&op.detail).to_owned();
            let wf = op.workflow.as_deref().unwrap_or(&op.command);
            (step, p.accent, format!("Agent · {wf}"))
        } else if let Some((wf, note, _)) = active_gui {
            (note.to_owned(), p.accent, wf.to_owned())
        } else if let Some(run) = last_run {
            let wf = run
                .workflow_name
                .trim_end_matches(" (dev-build-hub)")
                .trim();
            if let Some(det) = latest_detail {
                let (done, total, running_step, failed_step) = summarize_steps(det);
                if matches!(run.status, RunStatus::InProgress | RunStatus::Queued) {
                    let step = running_step.unwrap_or("准备云端环境");
                    let sub = if total > 0 {
                        format!("{wf} · 第 {}/{total} 步", (done + 1).min(total))
                    } else {
                        wf.to_owned()
                    };
                    (step.to_owned(), p.accent, sub)
                } else if run.status == RunStatus::Failure {
                    let title = failed_step
                        .map(|s| format!("失败：{s}"))
                        .unwrap_or_else(|| wf.to_owned());
                    let sub = if total > 0 {
                        format!("{done}/{total} 步骤 · {}", fmt_age(run.created_at))
                    } else {
                        fmt_age(run.created_at)
                    };
                    (title, p.danger, sub)
                } else {
                    let sub = if total > 0 {
                        format!("{done}/{total} 步骤 · {}", fmt_age(run.created_at))
                    } else {
                        fmt_age(run.created_at)
                    };
                    (wf.to_owned(), p.ink, sub)
                }
            } else {
                (wf.to_owned(), p.ink, fmt_age(run.created_at))
            }
        } else if state.fleet_loading && proj.git.remote_slug.is_some() {
            (
                "正在同步云端记录…".to_owned(),
                p.dim,
                proj.toolchain.summary.clone(),
            )
        } else {
            (
                "等待首次运行".to_owned(),
                p.sub,
                proj.toolchain.summary.clone(),
            )
        };

    let (rt_top, rt_bot) = two_line_rects(route_text_rect);
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(rt_top)
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            ui.add(
                egui::Label::new(RichText::new(&route_line1).size(13.0).color(route_col1))
                    .truncate(),
            );
        },
    );
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(rt_bot)
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            ui.add(
                egui::Label::new(RichText::new(&route_line2).size(11.5).color(p.dim)).truncate(),
            );
        },
    );

    // 4. 耗时（右对齐等宽）
    let dur_secs = if let Some(op) = active_agent {
        Some(
            chrono::Utc::now()
                .signed_duration_since(op.started_at)
                .num_seconds()
                .max(0) as u64,
        )
    } else if let Some((_, _, s)) = active_gui {
        Some(s)
    } else {
        last_run
            .and_then(|r| r.duration_secs)
            .or_else(|| latest_ev.and_then(|e| e.duration_secs).filter(|s| *s > 0))
    };
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(grid.duration)
            .layout(Layout::right_to_left(Align::Center)),
        |ui| {
            ui.label(
                RichText::new(fmt_duration(dur_secs))
                    .monospace()
                    .size(12.5)
                    .color(if is_running { p.accent } else { p.sub }),
            );
        },
    );

    // 5. 产物数（本地产物库已有文件时以雾蓝可点击徽标直达产物阅读器）
    let local_art_badge = crate::views::artifacts::has_local_artifacts_for(state, &proj.path);
    let artifact_str = local_art_badge
        .clone()
        .unwrap_or_else(|| infer_artifact_count(state, proj, latest_detail, latest_ev));
    let mut art_clicked = false;
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(grid.artifacts)
            .layout(Layout::right_to_left(Align::Center)),
        |ui| {
            if local_art_badge.is_some() {
                let art_resp = ui
                    .add(
                        egui::Label::new(
                            RichText::new(&artifact_str)
                                .monospace()
                                .size(12.5)
                                .color(p.accent),
                        )
                        .sense(Sense::click()),
                    )
                    .on_hover_text("本地产物已同步 · 点击直接查看截图 / 报告 / 成品");
                if art_resp.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if art_resp.clicked() {
                    art_clicked = true;
                }
            } else {
                ui.label(
                    RichText::new(&artifact_str)
                        .monospace()
                        .size(12.5)
                        .color(if artifact_str == "—" { p.dim } else { p.sub }),
                );
            }
        },
    );

    // 6. R2 缓存命中率（右对齐等宽）
    let (cache_txt, cache_col) =
        infer_cache_status(state, proj, latest_detail, active_agent, latest_ev, p);
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(grid.cache)
            .layout(Layout::right_to_left(Align::Center)),
        |ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(cache_txt)
                        .monospace()
                        .size(12.5)
                        .color(cache_col),
                )
                .truncate(),
            );
        },
    );

    // 7. 状态（右对齐）
    ui.allocate_new_ui(
        egui::UiBuilder::new()
            .max_rect(grid.status)
            .layout(Layout::right_to_left(Align::Center)),
        |ui| {
            ui.label(RichText::new(status_word).size(13.0).color(dot_col));
        },
    );

    (resp, art_clicked)
}

fn infer_artifact_count(
    state: &AppState,
    proj: &ProjectSnapshot,
    latest_detail: Option<&stratos_core::model::RunDetail>,
    latest_ev: Option<&AgentEvent>,
) -> String {
    if let Some(detail) = latest_detail {
        if !detail.artifacts.is_empty() {
            return format!("{} 项", detail.artifacts.len());
        }
    }
    if let Some(detail) = &state.run_detail {
        if proj
            .recent_runs
            .first()
            .is_some_and(|r| r.id == detail.summary.id)
            && !detail.artifacts.is_empty()
        {
            return format!("{} 项", detail.artifacts.len());
        }
    }
    if let Some(pulled) = state.pulled_by_project.get(&proj.path) {
        return format!("{} 个", pulled.files.len());
    }
    if let Some(ev) = latest_ev {
        if ev.command == "pull" {
            for word in ev.detail.split_whitespace() {
                if let Ok(n) = word.parse::<usize>() {
                    return format!("{n} 个");
                }
            }
        }
    }
    "—".to_owned()
}

fn infer_cache_status(
    state: &AppState,
    proj: &ProjectSnapshot,
    latest_detail: Option<&stratos_core::model::RunDetail>,
    active_agent: Option<&ActiveAgentOp>,
    latest_ev: Option<&AgentEvent>,
    p: Palette,
) -> (String, egui::Color32) {
    if let Some(s) = active_agent.and_then(|op| op.cache_summary.as_ref()) {
        return (s.clone(), p.ok);
    }
    if let Some(cm) = latest_detail.and_then(|d| d.extracted_cache.as_ref()) {
        let col = if cm.hit_rate_pct.is_some_and(|r| r > 0.0) {
            p.ok
        } else {
            p.sub
        };
        return (cm.summary_label.clone(), col);
    }
    if let Some(cm) = proj
        .recent_runs
        .first()
        .and_then(|r| r.cache_metric.as_ref())
    {
        let col = if cm.hit_rate_pct.is_some_and(|r| r > 0.0) {
            p.ok
        } else {
            p.sub
        };
        return (cm.summary_label.clone(), col);
    }
    if let Some(cm) = state
        .pulled_by_project
        .get(&proj.path)
        .and_then(|pl| pl.cache_metric.as_ref())
    {
        return (cm.summary_label.clone(), p.ok);
    }
    if let Some(s) = latest_ev.and_then(|ev| ev.cache_summary.as_ref()) {
        return (s.clone(), p.ok);
    }
    if let Some(s) = state
        .agent_events
        .iter()
        .find(|ev| ev.project_path.as_ref() == Some(&proj.path) && ev.cache_summary.is_some())
        .and_then(|ev| ev.cache_summary.as_ref())
    {
        return (s.clone(), p.ok);
    }
    if proj.toolchain.warmpack_in_r2 == Some(true) {
        return ("预热包命中".to_owned(), p.ok);
    }
    if matches!(
        proj.secrets.state,
        SecretState::ConfiguredHub | SecretState::ConfiguredLegacyMc
    ) {
        return ("R2 已连通".to_owned(), p.sub);
    }
    ("—".to_owned(), p.dim)
}

/// 底部内联 R2 存储总览条：总容量 / 10 GB 配额 + 6px 分段条 + 四前缀一行看清。
fn show_inline_storage_strip(
    ui: &mut Ui,
    state: &mut AppState,
    p: Palette,
    actions: &mut Vec<UiAction>,
) {
    let Some(r2) = &state.r2_report else {
        ui.horizontal(|ui| {
            ui.label(RichText::new("R2 存储").size(13.5).color(p.ink));
            ui.add_space(6.0);
            let (msg, col) = if state.r2_loading {
                ("正在读取存储配额…".to_owned(), p.dim)
            } else if let Some(err) = &state.r2_error {
                (format!("暂无法连接 R2（将自动重试）：{err}"), p.warn)
            } else {
                ("未读取".to_owned(), p.dim)
            };
            ui.add(egui::Label::new(RichText::new(msg).size(12.5).color(col)).truncate());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if text_button(ui, p, "重试读取", !state.r2_loading).clicked() {
                    actions.push(UiAction::RefreshR2 { force: true });
                }
            });
        });
        return;
    };

    let pct_col = if r2.used_pct >= 90.0 {
        p.danger
    } else if r2.used_pct >= 75.0 {
        p.warn
    } else {
        p.ink
    };

    ui.horizontal(|ui| {
        ui.label(RichText::new("R2 存储").size(14.0).color(p.ink));
        ui.add_space(6.0);
        ui.label(
            RichText::new(format!(
                "{} / {} · {:.1}%",
                fmt_bytes(r2.total_bytes),
                fmt_bytes(r2.quota_bytes),
                r2.used_pct
            ))
            .monospace()
            .size(13.0)
            .color(pct_col),
        );
        ui.label(
            RichText::new(format!("· {} 个对象", r2.total_objects))
                .size(12.0)
                .color(p.dim),
        );
        if let Some(warn) = &r2.warning {
            ui.label(RichText::new(format!("· {warn}")).size(11.5).color(p.warn));
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if text_button(ui, p, "预热包详情", true).clicked() {
                state.nav = NavSection::Radar;
            }
            if text_button(
                ui,
                p,
                if state.r2_loading { "扫描中…" } else { "实测容量" },
                !state.r2_loading,
            )
            .clicked()
            {
                actions.push(UiAction::RefreshR2 { force: true });
            }
        });
    });

    ui.add_space(8.0);

    let quota = r2.quota_bytes.max(1) as f32;
    let segs: Vec<BarSegment> = r2
        .prefixes
        .iter()
        .map(|pref| BarSegment {
            frac: pref.bytes as f32 / quota,
            color: p.prefix_tone(&pref.prefix),
            label: short_prefix_name(&pref.prefix, &pref.label).to_owned(),
            detail: format!("{} · {} 项", fmt_bytes(pref.bytes), pref.objects),
        })
        .collect();
    if thin_segmented_bar(ui, p, ui.available_width().max(240.0), 6.0, &segs).clicked() {
        state.nav = NavSection::Radar;
    }

    ui.add_space(8.0);

    ui.horizontal_wrapped(|ui| {
        for pref in &r2.prefixes {
            if pref.bytes == 0 && pref.objects == 0 {
                continue;
            }
            let tone = p.prefix_tone(&pref.prefix);
            let (d, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
            ui.painter().circle_filled(d.center(), 3.0, tone);
            ui.label(
                RichText::new(short_prefix_name(&pref.prefix, &pref.label))
                    .size(12.0)
                    .color(p.sub),
            );
            ui.label(
                RichText::new(format!("{} · {} 项", fmt_bytes(pref.bytes), pref.objects))
                    .monospace()
                    .size(11.5)
                    .color(p.dim),
            );
            ui.add_space(14.0);
        }
    });
}

fn short_prefix_name<'a>(prefix: &str, fallback: &'a str) -> &'a str {
    if prefix.starts_with("pack/") {
        "MC 预热与资产包"
    } else if prefix.starts_with("cache/") {
        "Gradle 缓存"
    } else if prefix.starts_with("sccache/rust") {
        "Rust 缓存"
    } else if prefix.starts_with("sccache/cpp") {
        "C/C++ 缓存"
    } else if prefix.starts_with("other/") {
        "其他"
    } else {
        fallback
    }
}

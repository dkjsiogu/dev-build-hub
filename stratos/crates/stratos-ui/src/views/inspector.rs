//! 项目详情画布（雾蓝风格）：无卡片套卡片，用 24px 标题、标签-值行、唯一雾蓝主按钮与 1px 细线呈现。

use crate::actions::UiAction;
use crate::state::{AppState, InspectorTab};
use crate::theme::{Palette, R, R_CARD};
use crate::views::ops::{ecosystem_label, run_status_style};
use crate::widgets::{
    fmt_age, fmt_bytes, fmt_duration, ghost_icon, hairline_h, info_row, open_external,
    paint_row_bg, primary_button, secondary_button, status_dot, surface_box, text_button,
    toggle_switch, underline_tab, Icon,
};
use egui::{
    Align, Color32, CornerRadius, Frame, Layout, Margin, RichText, ScrollArea, Sense, Stroke, Ui,
    pos2, vec2,
};
use stratos_core::model::{
    DispatchRequest, Ecosystem, HeadlessRequest, OnboardRequest, ProjectSnapshot, RepoVisibility,
    RunStatus, SecretState,
};

pub fn show_inspector(ui: &mut Ui, state: &mut AppState, p: Palette, actions: &mut Vec<UiAction>) {
    let Some(proj) = state.selected_snapshot().cloned() else {
        ui.add_space(48.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("选择左侧项目").size(16.0).color(p.sub));
            ui.add_space(4.0);
            ui.label(
                RichText::new("查看云端状态、运行日志、MC 实机截图或一键触发任务")
                    .size(13.0)
                    .color(p.dim),
            );
        });
        return;
    };

    // 1. Open Header directly on canvas
    ui.horizontal(|ui| {
        ui.label(RichText::new(&proj.name).size(24.0).color(p.ink));

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ghost_icon(ui, p, Icon::Close)
                .on_hover_text("从列表移出（不删除磁盘文件）")
                .clicked()
            {
                actions.push(UiAction::RemoveProject(proj.path.clone()));
            }
            let refreshing = state.refreshing_paths.contains_key(&proj.path);
            if secondary_button(ui, p, Some(Icon::Refresh), "", !refreshing)
                .on_hover_text("刷新此项目远端状态")
                .clicked()
            {
                actions.push(UiAction::RefreshProject {
                    path: proj.path.clone(),
                    with_remote: true,
                });
            }
            if secondary_button(ui, p, Some(Icon::Folder), "打开目录", true).clicked() {
                open_external(&proj.path.display().to_string());
            }
            let pinned = state.is_project_pinned(&proj.path);
            let pin_lbl = if pinned { "已置顶" } else { "置顶" };
            if text_button(ui, p, pin_lbl, true)
                .on_hover_text("在总览与项目列表中置顶显示")
                .clicked()
            {
                actions.push(UiAction::TogglePinProject(proj.path.clone()));
            }
        });
    });

    ui.add_space(4.0);

    // Quiet single metadata line (no rainbow capsules!)
    let mut meta = vec![ecosystem_label(proj.ecosystem).to_owned()];
    match proj.visibility {
        RepoVisibility::Public => meta.push("公开免费".to_owned()),
        RepoVisibility::Private => meta.push("私有额度".to_owned()),
        RepoVisibility::Unknown => {}
    }
    if let Some(br) = &proj.git.branch {
        meta.push(format!("分支 {br}"));
    }
    if let Some(slug) = &proj.git.remote_slug {
        meta.push(slug.clone());
    }
    ui.label(RichText::new(meta.join("  ·  ")).size(13.0).color(p.dim));

    ui.add_space(12.0);

    // 2. Clean underline tabs
    ui.horizontal(|ui| {
        if underline_tab(ui, p, "概览", state.inspector_tab == InspectorTab::Actions).clicked() {
            state.inspector_tab = InspectorTab::Actions;
        }
        if underline_tab(
            ui,
            p,
            &format!("运行日志（{}）", proj.recent_runs.len()),
            state.inspector_tab == InspectorTab::Runs,
        )
        .clicked()
        {
            state.inspector_tab = InspectorTab::Runs;
            if state.selected_run_id.is_none() {
                if let (Some(slug), Some(first)) =
                    (&proj.git.remote_slug, proj.recent_runs.first())
                {
                    state.selected_run_id = Some(first.id);
                    state.run_detail_loading = true;
                    actions.push(UiAction::LoadRunDetail {
                        slug: slug.clone(),
                        run_id: first.id,
                        include_logs: true,
                    });
                }
            }
        }
        if underline_tab(ui, p, "产物与审图", state.inspector_tab == InspectorTab::Artifacts)
            .clicked()
        {
            state.inspector_tab = InspectorTab::Artifacts;
        }
    });
    hairline_h(ui, p);
    ui.add_space(16.0);

    match state.inspector_tab {
        InspectorTab::Actions => show_overview_tab(ui, state, &proj, p, actions),
        InspectorTab::Runs => show_runs_tab(ui, state, &proj, p, actions),
        InspectorTab::Artifacts => show_artifacts_tab(ui, state, &proj, p, actions),
    }
}

fn show_overview_tab(
    ui: &mut Ui,
    state: &mut AppState,
    proj: &ProjectSnapshot,
    p: Palette,
    actions: &mut Vec<UiAction>,
) {
    ScrollArea::vertical()
        .id_salt("fog_detail_overview")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Key-Value Info Block (flat hairline layout — zero outer card clutter)
            let cache_state = match proj.secrets.state {
                SecretState::ConfiguredHub | SecretState::ConfiguredLegacyMc => {
                    ("R2 跨仓缓存已配置", Some(p.ok))
                }
                SecretState::NotFoundRepoLevel => ("自动缓存（组织级 R2 或本地降级）", Some(p.sub)),
                SecretState::UnknownNoRemote => ("无 GitHub 远端", Some(p.dim)),
                SecretState::Unavailable => ("离线模式", Some(p.dim)),
            };

            if !proj.toolchain.summary.is_empty() {
                info_row(ui, p, "工具链", &proj.toolchain.summary, None);
                ui.add_space(6.0);
            }
            info_row(
                ui,
                p,
                "云端接入",
                if proj.is_onboarded {
                    "已接入 dev-build-hub@v1"
                } else if proj.has_custom_pipeline {
                    "已有自定义 CI（建议嵌入调用）"
                } else {
                    "尚未接入"
                },
                Some(if proj.is_onboarded { p.ok } else { p.warn }),
            );
            ui.add_space(6.0);
            info_row(ui, p, "缓存通道", cache_state.0, cache_state.1);
            if let Some(hit) = proj.toolchain.warmpack_in_r2 {
                ui.add_space(6.0);
                info_row(
                    ui,
                    p,
                    "MC 预热包",
                    if hit { "R2 已命中（温启动）" } else { "R2 未命中（需预热一次）" },
                    Some(if hit { p.ok } else { p.warn }),
                );
            }
            if proj.git.dirty_files > 0 || proj.git.ahead > 0 {
                ui.add_space(6.0);
                info_row(
                    ui,
                    p,
                    "本地工作区",
                    &format!(
                        "{} 处未提交 · {} 个待推送提交",
                        proj.git.dirty_files, proj.git.ahead
                    ),
                    Some(p.sub),
                );
            }

            ui.add_space(16.0);
            hairline_h(ui, p);
            ui.add_space(16.0);

            if proj.is_onboarded {
                // Primary Action Row: AT MOST ONE solid fog-blue primary button, rest quiet secondary!
                let can_dispatch = !state.dispatch_busy && proj.git.remote_slug.is_some();

                ui.horizontal_wrapped(|ui| match proj.ecosystem {
                    Ecosystem::Rust => {
                        if primary_button(ui, p, Some(Icon::Play), "云端测试", can_dispatch)
                            .on_hover_text("在云端运行 cargo test 与 clippy")
                            .clicked()
                        {
                            actions.push(UiAction::Dispatch(DispatchRequest {
                                dir: proj.path.clone(),
                                workflow: None,
                                ref_branch: non_empty(&state.form.branch),
                                release: false,
                                warm: false,
                                push_first: state.form.push_first,
                                inputs: Vec::new(),
                                watch: true,
                                pull_dir: None,
                                pull_to_vault: false,
                            }));
                        }
                        if secondary_button(ui, p, Some(Icon::Rocket), "满血正式发布", can_dispatch)
                            .on_hover_text("opt-level=3 · fat-LTO · 单 codegen-unit 并上传产物")
                            .clicked()
                        {
                            actions.push(UiAction::Dispatch(DispatchRequest {
                                dir: proj.path.clone(),
                                workflow: None,
                                ref_branch: non_empty(&state.form.branch),
                                release: true,
                                warm: false,
                                push_first: state.form.push_first,
                                inputs: Vec::new(),
                                watch: true,
                                pull_dir: None,
                                pull_to_vault: false,
                            }));
                        }
                    }
                    Ecosystem::MinecraftMod => {
                        if primary_button(ui, p, Some(Icon::Play), "云端构建", can_dispatch)
                            .clicked()
                        {
                            actions.push(UiAction::Dispatch(DispatchRequest {
                                dir: proj.path.clone(),
                                workflow: None,
                                ref_branch: non_empty(&state.form.branch),
                                release: false,
                                warm: false,
                                push_first: state.form.push_first,
                                inputs: Vec::new(),
                                watch: true,
                                pull_dir: None,
                                pull_to_vault: false,
                            }));
                        }
                        if secondary_button(ui, p, Some(Icon::Flame), "刷新预热包", can_dispatch)
                            .clicked()
                        {
                            actions.push(UiAction::Dispatch(DispatchRequest {
                                dir: proj.path.clone(),
                                workflow: None,
                                ref_branch: non_empty(&state.form.branch),
                                release: false,
                                warm: true,
                                push_first: state.form.push_first,
                                inputs: Vec::new(),
                                watch: true,
                                pull_dir: None,
                                pull_to_vault: false,
                            }));
                        }
                    }
                    _ => {
                        if primary_button(ui, p, Some(Icon::Play), "云端编译与测试", can_dispatch)
                            .clicked()
                        {
                            actions.push(UiAction::Dispatch(DispatchRequest {
                                dir: proj.path.clone(),
                                workflow: None,
                                ref_branch: non_empty(&state.form.branch),
                                release: false,
                                warm: false,
                                push_first: state.form.push_first,
                                inputs: Vec::new(),
                                watch: true,
                                pull_dir: None,
                                pull_to_vault: false,
                            }));
                        }
                    }
                });

                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("目标分支").size(12.5).color(p.dim));
                    ui.add(
                        egui::TextEdit::singleline(&mut state.form.branch).desired_width(150.0),
                    );
                    ui.add_space(10.0);
                    let push_lbl = if proj.git.ahead > 0 {
                        format!("触发前自动推送（{} 个提交）", proj.git.ahead)
                    } else {
                        "触发前自动 git push".to_owned()
                    };
                    toggle_switch(ui, p, &mut state.form.push_first, &push_lbl);
                });

                // MC Headless Section (only for MC mods, flat & restrained)
                if proj.ecosystem == Ecosystem::MinecraftMod || proj.has_headless {
                    ui.add_space(16.0);
                    hairline_h(ui, p);
                    ui.add_space(14.0);
                    ui.label(RichText::new("云端无头实机验收").size(14.5).color(p.ink));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("场景").size(13.0).color(p.sub));
                        ui.add(
                            egui::TextEdit::singleline(&mut state.form.scenarios)
                                .hint_text("coreStudioShot")
                                .desired_width(220.0),
                        );
                        let can_headless = !state.dispatch_busy
                            && proj.has_headless
                            && proj.git.remote_slug.is_some()
                            && !state.form.scenarios.trim().is_empty();
                        if secondary_button(
                            ui,
                            p,
                            Some(Icon::Camera),
                            "启动棚拍并拉图",
                            can_headless,
                        )
                        .clicked()
                        {
                            let scenarios = state
                                .form
                                .scenarios
                                .split([',', ' ', '\n'])
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(ToOwned::to_owned)
                                .collect();
                            let props = state
                                .form
                                .props_multiline
                                .lines()
                                .map(str::trim)
                                .filter(|s| !s.is_empty() && !s.starts_with('#'))
                                .map(ToOwned::to_owned)
                                .collect();
                            actions.push(UiAction::DispatchHeadless(HeadlessRequest {
                                dir: proj.path.clone(),
                                scenarios,
                                props,
                                ref_branch: non_empty(&state.form.branch),
                                artifact_name: non_empty(&state.form.artifact_name),
                                push_first: state.form.push_first,
                                watch: true,
                                pull_dir: None,
                                pull_to_vault: false,
                            }));
                        }
                    });
                    ui.add_space(6.0);
                    ui.collapsing(RichText::new("附加 -D 属性与产物名").size(12.0).color(p.dim), |ui| {
                        ui.add_space(4.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut state.form.artifact_name)
                                .hint_text("产物名")
                                .desired_width(240.0),
                        );
                        ui.add_space(4.0);
                        ui.add(
                            egui::TextEdit::multiline(&mut state.form.props_multiline)
                                .hint_text("每行一条 key=value")
                                .desired_rows(2)
                                .desired_width(340.0),
                        );
                    });
                }

                // Inline Recent Runs (clean hairline rows, zero boxes!)
                ui.add_space(18.0);
                hairline_h(ui, p);
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("最近运行").size(14.5).color(p.ink));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !proj.recent_runs.is_empty()
                            && text_button(ui, p, "拉取最新产物", !state.pull_busy).clicked()
                        {
                            actions.push(UiAction::PullArtifacts {
                                dir: proj.path.clone(),
                                run_id: proj.recent_runs.first().map(|r| r.id),
                                artifact: None,
                                force: false,
                            });
                        }
                    });
                });
                ui.add_space(8.0);

                if proj.recent_runs.is_empty() {
                    ui.label(RichText::new("暂无云端运行记录").size(13.0).color(p.dim));
                } else {
                    for (idx, run) in proj.recent_runs.iter().take(5).enumerate() {
                        let (col, lbl) = run_status_style(p, run.status);
                        let (rect, resp) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
                        paint_row_bg(ui, p, rect, false, &resp);
                        let inner = rect.shrink2(vec2(8.0, 6.0));
                        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(inner), |ui| {
                            ui.horizontal_centered(|ui| {
                                status_dot(
                                    ui,
                                    col,
                                    matches!(run.status, RunStatus::InProgress | RunStatus::Queued),
                                );
                                ui.label(
                                    RichText::new(friendly_wf(&run.workflow_name))
                                        .size(13.5)
                                        .color(p.ink),
                                );
                                ui.label(RichText::new(&run.branch).monospace().size(12.0).color(p.dim));
                                if let Some(cm) = &run.cache_metric {
                                    ui.label(RichText::new(&cm.summary_label).size(12.0).color(p.ok));
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if !run.url.is_empty()
                                        && ghost_icon(ui, p, Icon::External).clicked()
                                    {
                                        open_external(&run.url);
                                    }
                                    ui.label(
                                        RichText::new(format!(
                                            "{} · {} · {}",
                                            lbl,
                                            fmt_duration(run.duration_secs),
                                            fmt_age(run.created_at)
                                        ))
                                        .size(12.0)
                                        .color(col),
                                    );
                                });
                            });
                        });
                        if resp.clicked() {
                            state.selected_run_id = Some(run.id);
                            state.inspector_tab = InspectorTab::Runs;
                            if let Some(slug) = &proj.git.remote_slug {
                                state.run_detail_loading = true;
                                actions.push(UiAction::LoadRunDetail {
                                    slug: slug.clone(),
                                    run_id: run.id,
                                    include_logs: true,
                                });
                            }
                        }
                        if idx + 1 < proj.recent_runs.len().min(5) {
                            hairline_h(ui, p);
                        }
                    }
                }

                // Discreet maintenance drawer
                ui.add_space(18.0);
                hairline_h(ui, p);
                ui.add_space(10.0);
                ui.collapsing(
                    RichText::new("高级维护（重新生成工作流配置）").size(12.5).color(p.dim),
                    |ui| {
                        ui.add_space(8.0);
                        show_onboard_section(ui, state, proj, p, actions);
                    },
                );
            } else {
                // Not onboarded yet
                ui.label(RichText::new("接入云端算力").size(15.0).color(p.ink));
                ui.add_space(4.0);
                ui.label(
                    RichText::new("为项目生成云端构建配置并自动连接 R2 跨仓缓存，不改动任何源码。")
                        .size(13.0)
                        .color(p.sub),
                );
                ui.add_space(12.0);
                show_onboard_section(ui, state, proj, p, actions);
            }
        });
}

fn show_onboard_section(
    ui: &mut Ui,
    state: &mut AppState,
    proj: &ProjectSnapshot,
    p: Palette,
    actions: &mut Vec<UiAction>,
) {
    if proj.ecosystem == Ecosystem::MinecraftMod {
        toggle_switch(ui, p, &mut state.form.with_headless, "同时生成云端无头验收工作流");
        ui.add_space(6.0);
    }
    toggle_switch(ui, p, &mut state.form.no_secrets, "暂不同步 R2 密钥（使用本地降级缓存）");
    ui.add_space(12.0);

    let req = |dry_run: bool| OnboardRequest {
        dir: proj.path.clone(),
        kind: None,
        with_headless: state.form.with_headless && proj.ecosystem == Ecosystem::MinecraftMod,
        headless_prefix: non_empty(&state.form.headless_prefix),
        no_secrets: state.form.no_secrets,
        commit: false,
        dry_run,
        tasks: None,
        project_path: None,
        hub_repo: None,
    };

    ui.horizontal(|ui| {
        if primary_button(
            ui,
            p,
            Some(Icon::Check),
            if proj.is_onboarded { "更新配置" } else { "一键接入云端" },
            !state.onboard_busy,
        )
        .clicked()
        {
            actions.push(UiAction::ApplyOnboard(req(false)));
        }
        if secondary_button(ui, p, Some(Icon::Logs), "先预览变更", !state.onboard_busy).clicked() {
            actions.push(UiAction::PreviewOnboard(req(true)));
        }
    });

    if let Some((preview_path, res)) = &state.onboard_preview {
        if preview_path == &proj.path {
            ui.add_space(12.0);
            surface_box(ui, p, |ui| {
                ui.style_mut().interaction.selectable_labels = true;
                ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                    ui.label(
                        RichText::new(&res.output)
                            .monospace()
                            .size(11.5)
                            .color(p.sub),
                    );
                });
            });
        }
    }
}

fn show_runs_tab(
    ui: &mut Ui,
    state: &mut AppState,
    proj: &ProjectSnapshot,
    p: Palette,
    actions: &mut Vec<UiAction>,
) {
    if proj.recent_runs.is_empty() {
        ui.label(RichText::new("暂无云端运行记录").size(13.5).color(p.dim));
        return;
    }

    // Compact selectable run list
    ScrollArea::vertical()
        .id_salt("fog_runs_list")
        .max_height(130.0)
        .show(ui, |ui| {
            for (idx, run) in proj.recent_runs.iter().enumerate() {
                let is_sel = state.selected_run_id == Some(run.id);
                let (col, lbl) = run_status_style(p, run.status);
                let (rect, resp) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
                paint_row_bg(ui, p, rect, is_sel, &resp);
                let inner = rect.shrink2(vec2(8.0, 5.0));
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(inner), |ui| {
                    ui.horizontal_centered(|ui| {
                        status_dot(
                            ui,
                            col,
                            matches!(run.status, RunStatus::InProgress | RunStatus::Queued),
                        );
                        ui.label(
                            RichText::new(friendly_wf(&run.workflow_name))
                                .size(13.0)
                                .color(if is_sel { p.ink } else { p.sub }),
                        );
                        ui.label(RichText::new(&run.branch).monospace().size(11.5).color(p.dim));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} · {} · {}",
                                    lbl,
                                    fmt_duration(run.duration_secs),
                                    fmt_age(run.created_at)
                                ))
                                .size(11.5)
                                .color(col),
                            );
                        });
                    });
                });
                if resp.clicked() {
                    state.selected_run_id = Some(run.id);
                    if let Some(slug) = &proj.git.remote_slug {
                        state.run_detail_loading = true;
                        actions.push(UiAction::LoadRunDetail {
                            slug: slug.clone(),
                            run_id: run.id,
                            include_logs: true,
                        });
                    }
                }
                if idx + 1 < proj.recent_runs.len() {
                    hairline_h(ui, p);
                }
            }
        });

    ui.add_space(12.0);
    hairline_h(ui, p);
    ui.add_space(12.0);

    if state.run_detail_loading {
        ui.horizontal(|ui| {
            status_dot(ui, p.accent, true);
            ui.label(RichText::new("正在拉取步骤与日志…").size(13.0).color(p.sub));
        });
        return;
    }

    let Some(detail) = state.run_detail.as_ref() else {
        ui.label(RichText::new("点击上方任意记录查看日志与缓存命中率").size(13.0).color(p.dim));
        return;
    };

    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!("运行 #{}", detail.summary.id))
                .monospace()
                .size(13.5)
                .color(p.ink),
        );
        if let Some(cm) = &detail.extracted_cache {
            ui.label(
                RichText::new(format!("·  缓存命中 {}", cm.summary_label))
                    .size(13.0)
                    .color(p.ok),
            );
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if !detail.summary.url.is_empty()
                && text_button(ui, p, "GitHub", true).clicked()
            {
                open_external(&detail.summary.url);
            }
            if !detail.artifacts.is_empty()
                && secondary_button(ui, p, Some(Icon::Download), "拉取产物", !state.pull_busy)
                    .clicked()
            {
                actions.push(UiAction::PullArtifacts {
                    dir: proj.path.clone(),
                    run_id: Some(detail.summary.id),
                    artifact: None,
                    force: false,
                });
            }
        });
    });

    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut state.log_filter)
                .hint_text("筛选日志关键字…")
                .desired_width(200.0),
        );
        toggle_switch(ui, p, &mut state.log_errors_only, "仅看告警 / 错误 / 汇总");
        ui.label(
            RichText::new(format!("{} 行", detail.log_lines.len()))
                .monospace()
                .size(11.5)
                .color(p.dim),
        );
    });

    ui.add_space(8.0);

    let indices = state.log_filter_cache.get_or_compute(
        detail.summary.id,
        &detail.log_lines,
        &state.log_filter,
        state.log_errors_only,
    );

    Frame::NONE
        .fill(p.rail)
        .stroke(Stroke::new(1.0_f32, p.hairline))
        .corner_radius(CornerRadius::same(R))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.style_mut().interaction.selectable_labels = true;
            let row_h = 17.0;
            let avail_h = (ui.available_height() - 10.0).clamp(180.0, 480.0);
            ScrollArea::both()
                .id_salt("fog_virtual_log")
                .max_height(avail_h)
                .stick_to_bottom(true)
                .show_rows(ui, row_h, indices.len(), |ui, range| {
                    for &line_idx in &indices[range] {
                        let line = &detail.log_lines[line_idx];
                        let col = log_line_color(p, line);
                        ui.add(
                            egui::Label::new(
                                RichText::new(line).monospace().size(11.5).color(col),
                            )
                            .wrap_mode(egui::TextWrapMode::Extend),
                        );
                    }
                });
        });
}

fn show_artifacts_tab(
    ui: &mut Ui,
    state: &mut AppState,
    proj: &ProjectSnapshot,
    p: Palette,
    actions: &mut Vec<UiAction>,
) {
    ui.horizontal(|ui| {
        let can_pull = !state.pull_busy && !proj.recent_runs.is_empty();
        if primary_button(
            ui,
            p,
            Some(Icon::Download),
            if state.pull_busy { "拉取中…" } else { "拉取最近一次产物" },
            can_pull,
        )
        .clicked()
        {
            let run_id = state
                .selected_run_id
                .or_else(|| proj.recent_runs.first().map(|r| r.id));
            actions.push(UiAction::PullArtifacts {
                dir: proj.path.clone(),
                run_id,
                artifact: None,
                force: false,
            });
        }

        if secondary_button(ui, p, Some(Icon::Refresh), "刷新产物库", true).clicked() {
            actions.push(UiAction::RefreshArtifacts);
        }
    });

    if let Some(detail) = &state.run_detail {
        if !detail.artifacts.is_empty() {
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                for art in &detail.artifacts {
                    if secondary_button(
                        ui,
                        p,
                        Some(Icon::Download),
                        &format!("{} ({})", art.name, fmt_bytes(art.size_bytes)),
                        !art.expired && !state.pull_busy,
                    )
                    .clicked()
                    {
                        actions.push(UiAction::PullArtifacts {
                            dir: proj.path.clone(),
                            run_id: Some(detail.summary.id),
                            artifact: Some(art.name.clone()),
                            force: false,
                        });
                    }
                }
            });
        }
    }

    ui.add_space(12.0);
    hairline_h(ui, p);
    ui.add_space(12.0);

    let bundle_indices = state.bundle_indices_for_project(&proj.path);

    if bundle_indices.is_empty() {
        ui.label(
            RichText::new(
                "尚未拉取此项目的本地产物。点击上方按钮拉取，或由 AI Agent 调用 stratos pull / headless --pull 后会自动同步显示。",
            )
            .size(13.0)
            .color(p.dim),
        );
        return;
    }

    // 若该项目有多次运行产物，顶部展示安静的切换条
    let current_id = state
        .selected_bundle_id
        .as_deref()
        .filter(|sel| {
            bundle_indices
                .iter()
                .any(|&i| state.artifact_bundles[i].id == *sel)
        })
        .map(str::to_owned)
        .unwrap_or_else(|| state.artifact_bundles[bundle_indices[0]].id.clone());
    if state.selected_bundle_id.as_deref() != Some(current_id.as_str()) {
        state.select_artifact_bundle(current_id.clone());
    }

    if bundle_indices.len() > 1 {
        let mut switch_to: Option<String> = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            for &idx in &bundle_indices {
                let b = &state.artifact_bundles[idx];
                let active = b.id == current_id;
                let tag = if b.run_id > 0 {
                    format!(
                        "#{} · {}",
                        b.run_id,
                        crate::views::artifacts::bundle_compact_badge(b)
                    )
                } else {
                    crate::views::artifacts::bundle_compact_badge(b)
                };
                if secondary_button(ui, p, None, &tag, !active).clicked() {
                    switch_to = Some(b.id.clone());
                }
            }
        });
        ui.add_space(10.0);
        if let Some(id) = switch_to {
            state.select_artifact_bundle(id);
        }
    }

    let active_id = state
        .selected_bundle_id
        .clone()
        .unwrap_or(current_id);
    let detail_matches = state
        .selected_bundle_detail
        .as_ref()
        .is_some_and(|d| d.id == active_id);
    if detail_matches {
        if let Some(bundle) = state.selected_bundle_detail.take() {
            crate::views::artifacts::show_bundle_reader(ui, state, &bundle, p, actions);
            state.selected_bundle_detail = Some(bundle);
        }
    } else if let Some((eid, err)) = state.bundle_detail_error.clone() {
        if eid == active_id {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("无法读取产物明细：{err}"))
                        .size(13.0)
                        .color(p.warn),
                );
                if text_button(ui, p, "重试", true).clicked() {
                    state.bundle_detail_error = None;
                }
            });
        }
    } else {
        ui.horizontal(|ui| {
            status_dot(ui, p.accent, state.bundle_detail_loading);
            ui.label(RichText::new("正在读取产物明细…").size(13.0).color(p.sub));
        });
    }
}

/// 全屏高清缩放 / 拖拽 / 双图对比审图灯箱。
pub fn show_lightbox(
    ctx: &egui::Context,
    state: &mut AppState,
    p: Palette,
    actions: &mut Vec<UiAction>,
) {
    let Some(mut lb) = state.lightbox.clone() else {
        return;
    };

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        state.lightbox = None;
        state.images.clear();
        return;
    }
    if ctx.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
        lb.step(-1);
    }
    if ctx.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
        lb.step(1);
    }

    let mut close = false;
    egui::Area::new(egui::Id::new("stratos_lightbox_overlay"))
        .order(egui::Order::Foreground)
        .fixed_pos(egui::Pos2::ZERO)
        .show(ctx, |ui| {
            let screen = ctx.screen_rect();
            ui.painter()
                .rect_filled(screen, 0.0, Color32::from_black_alpha(232));

            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(screen.shrink(24.0)), |ui| {
                Frame::NONE
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.hairline))
                    .corner_radius(CornerRadius::same(R_CARD))
                    .inner_margin(Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let cur_name = lb
                                .current()
                                .and_then(|f| f.file_name())
                                .and_then(|s| s.to_str())
                                .unwrap_or("image");
                            ui.label(
                                RichText::new(format!("{} / {}", lb.index + 1, lb.images.len()))
                                    .monospace()
                                    .size(12.5)
                                    .color(p.accent),
                            );
                            ui.label(RichText::new(cur_name).monospace().size(13.0).color(p.ink));

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if secondary_button(ui, p, Some(Icon::Close), "关闭", true)
                                    .clicked()
                                {
                                    close = true;
                                }
                                if text_button(ui, p, "下一张", lb.images.len() > 1).clicked() {
                                    lb.step(1);
                                }
                                if text_button(ui, p, "上一张", lb.images.len() > 1).clicked() {
                                    lb.step(-1);
                                }
                                if lb.images.len() > 1 {
                                    let cmp = if lb.compare_index.is_some() {
                                        "单图"
                                    } else {
                                        "双图对比"
                                    };
                                    if text_button(ui, p, cmp, true).clicked() {
                                        lb.compare_index = if lb.compare_index.is_some() {
                                            None
                                        } else {
                                            Some((lb.index + 1) % lb.images.len())
                                        };
                                    }
                                }
                                if text_button(ui, p, "适应窗口", true).clicked() {
                                    lb.reset_view();
                                }
                                ui.label(
                                    RichText::new(format!("{:.0}%", lb.zoom * 100.0))
                                        .monospace()
                                        .size(12.0)
                                        .color(p.dim),
                                );
                            });
                        });
                    });

                ui.add_space(12.0);
                let vp_rect = ui.available_rect_before_wrap();
                let resp = ui.allocate_rect(vp_rect, Sense::click_and_drag());

                if resp.hovered() {
                    let scroll_y = ctx.input(|i| i.raw_scroll_delta.y);
                    if scroll_y.abs() > 0.1 {
                        let factor = (1.0 + scroll_y * 0.0025).clamp(0.75, 1.35);
                        lb.zoom = (lb.zoom * factor).clamp(0.25, 6.0);
                        lb.fit_mode = false;
                    }
                }
                if resp.dragged() {
                    lb.pan += resp.drag_delta();
                    lb.fit_mode = false;
                }

                let paths: Vec<std::path::PathBuf> = match (lb.current(), lb.compare_target()) {
                    (Some(a), Some(b)) => vec![a.clone(), b.clone()],
                    (Some(a), None) => vec![a.clone()],
                    _ => Vec::new(),
                };
                let count = paths.len().max(1);
                let slot_w = (vp_rect.width() - (count as f32 - 1.0) * 12.0) / count as f32;

                for (slot_i, path) in paths.iter().enumerate() {
                    let slot = egui::Rect::from_min_size(
                        pos2(vp_rect.left() + slot_i as f32 * (slot_w + 12.0), vp_rect.top()),
                        vec2(slot_w, vp_rect.height()),
                    );
                    ui.painter().rect_filled(slot, CornerRadius::same(R), p.rail);
                    let clipped = ui.painter().with_clip_rect(slot);
                    if let Some(tex) = state.images.get(path) {
                        let ts = tex.size_vec2();
                        let fit = (slot.width() / ts.x.max(1.0)).min(slot.height() / ts.y.max(1.0));
                        let scale = if lb.fit_mode { fit } else { fit * lb.zoom };
                        let draw_rect = egui::Rect::from_center_size(slot.center() + lb.pan, ts * scale);
                        clipped.image(
                            tex.id(),
                            draw_rect,
                            egui::Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    } else {
                        if !state.images.is_pending(path) && state.images.error_for(path).is_none()
                        {
                            state.images.mark_pending(path.clone());
                            actions.push(UiAction::RequestImage(path.clone()));
                        }
                        clipped.text(
                            slot.center(),
                            egui::Align2::CENTER_CENTER,
                            "读取截图中…",
                            egui::FontId::proportional(14.0),
                            p.sub,
                        );
                    }
                }
            });
        });

    if close {
        state.lightbox = None;
        state.images.clear();
    } else {
        state.lightbox = Some(lb);
    }
}

fn friendly_wf(raw: &str) -> &str {
    raw.trim_end_matches(" (dev-build-hub)").trim()
}

fn log_line_color(p: Palette, line: &str) -> Color32 {
    let low = line.to_lowercase();
    if low.contains("error") || low.contains("failed") || low.contains("::error::") {
        p.danger
    } else if low.contains("warning") || low.contains("::warning::") {
        p.warn
    } else if low.contains("from-cache")
        || low.contains("命中")
        || low.contains("successful")
        || low.contains("reusing configuration cache")
    {
        p.ok
    } else if line.starts_with("===") || line.contains("[dev-build-hub") {
        p.accent
    } else {
        p.sub
    }
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_owned())
    }
}

use crate::actions::UiAction;
use crate::fonts::install_system_fonts;
use crate::state::{AppState, InspectorTab, LiveOpEntry, NavSection, Toast};
use crate::theme::{apply_theme, hover_amount, mix, spring_rect_on_key, Palette, ThemeMode, R, R_CARD};
use crate::views::{artifacts, fleet, inspector, monitor, radar, system};
use crate::widgets::{
    fmt_bytes, hairline_h, inline_icon, primary_button, secondary_button, text_button,
    thin_segmented_bar, BarSegment, Icon, PickOutcome,
};
use crate::worker::{WorkerBridge, WorkerCmd, WorkerEvent};
use crossbeam_channel::{unbounded, Receiver};
use egui::{
    Align, Align2, Color32, CornerRadius, Frame, Key, Layout, Margin, Modifiers, Pos2, RichText,
    Sense, Stroke, Vec2, pos2, vec2,
};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use stratos_core::{config, StratosEngine};

pub struct StratosApp {
    state: AppState,
    palette: Palette,
    worker: WorkerBridge,
    events_rx: Receiver<WorkerEvent>,
}

impl StratosApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_system_fonts(&cc.egui_ctx);
        let cfg = config::load_config().unwrap_or_default();
        let state = AppState::new(cfg.clone());
        let palette = Palette::for_mode(state.theme);
        apply_theme(&cc.egui_ctx, palette);

        let (events_tx, events_rx) = unbounded();
        let worker = WorkerBridge::spawn(cc.egui_ctx.clone(), events_tx, cfg);
        worker.send(WorkerCmd::Boot);

        let mut app = Self {
            state,
            palette,
            worker,
            events_rx,
        };
        app.state.fleet_loading = true;
        app.state.r2_loading = true;
        app
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.events_rx.try_recv() {
            match ev {
                WorkerEvent::ConfigUpdated(cfg) => {
                    let cfg = *cfg;
                    self.state.hub_root_input = cfg
                        .hub_root
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default();
                    self.state.config = cfg;
                }
                WorkerEvent::AgentActivityUpdated { active_ops, events } => {
                    self.state.agent_active_ops = active_ops;
                    self.state.agent_events = events;
                    self.state.last_sync_at = Some(chrono::Utc::now());
                }
                WorkerEvent::HealthLoaded(h) => {
                    let h = *h;
                    if self.state.hub_root_input.is_empty() {
                        if let Some(root) = &h.hub_root {
                            self.state.hub_root_input = root.display().to_string();
                        }
                    }
                    self.state.health = Some(h);
                }
                WorkerEvent::R2Loaded(res) => {
                    self.state.r2_loading = false;
                    match *res {
                        Ok(report) => {
                            self.state.r2_error = None;
                            self.state.r2_report = Some(report);
                        }
                        Err(e) => {
                            self.state.r2_error = Some(e.clone());
                            self.state.push_toast(Toast::error(format!("R2 读取失败：{e}")));
                        }
                    }
                }
                WorkerEvent::FocusWindow => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                WorkerEvent::FleetLoaded {
                    mut snapshots,
                    is_final,
                    generation,
                } => {
                    if generation < self.state.fleet_generation {
                        continue;
                    }
                    self.state.fleet_generation = generation;
                    if !is_final && !self.state.projects.is_empty() {
                        // Keep previously hydrated remote runs/visibility/secrets while re-fetching so rows never flash blank
                        for snap in &mut snapshots {
                            if let Some(prev) =
                                self.state.projects.iter().find(|p| p.path == snap.path)
                            {
                                if snap.recent_runs.is_empty() && !prev.recent_runs.is_empty() {
                                    snap.recent_runs = prev.recent_runs.clone();
                                }
                                if snap.visibility == stratos_core::model::RepoVisibility::Unknown {
                                    snap.visibility = prev.visibility;
                                }
                                if snap.secrets.state
                                    == stratos_core::model::SecretState::Unavailable
                                {
                                    snap.secrets = prev.secrets.clone();
                                }
                                if snap.toolchain.warmpack_in_r2.is_none() {
                                    snap.toolchain.warmpack_in_r2 = prev.toolchain.warmpack_in_r2;
                                }
                                if snap.toolchain.assets_in_r2.is_none() {
                                    snap.toolchain.assets_in_r2 = prev.toolchain.assets_in_r2;
                                }
                            }
                        }
                    }
                    if is_final {
                        self.state.fleet_loading = false;
                        self.state.refreshing_paths.clear();
                    }
                    self.state.projects = snapshots;
                    if let Some(sel) = &self.state.selected_project {
                        if !self.state.projects.iter().any(|p| &p.path == sel) {
                            self.state.selected_project = None;
                        }
                    }
                    if self.state.selected_project.is_none() {
                        if let Some(first) = self.state.projects.first().cloned() {
                            self.state.select_project(first.path);
                        }
                    }
                }
                WorkerEvent::FleetRemoteDone { generation } => {
                    if generation < self.state.fleet_generation {
                        continue;
                    }
                    self.state.fleet_loading = false;
                    self.state.refreshing_paths.clear();
                    self.state.last_sync_at = Some(chrono::Utc::now());
                }
                WorkerEvent::ProjectLoaded {
                    path,
                    result,
                    generation,
                } => {
                    self.state.refreshing_paths.remove(&path);
                    if generation < self.state.fleet_generation {
                        continue;
                    }
                    match *result {
                        Ok(snap) => {
                            let is_selected =
                                self.state.selected_project.as_ref() == Some(&snap.path);
                            self.state.upsert_project(snap.clone());
                            if is_selected && self.state.form.branch.is_empty() {
                                self.state.form.sync_from_project(&snap);
                            }
                        }
                        Err(e) => self.state.push_toast(Toast::error(format!("刷新失败：{e}"))),
                    }
                }
                WorkerEvent::LatestRunMetaLoaded {
                    project_path,
                    detail,
                } => {
                    let detail = *detail;
                    if let Some(cm) = &detail.extracted_cache {
                        if let Some(proj) = self
                            .state
                            .projects
                            .iter_mut()
                            .find(|p| p.path == project_path)
                        {
                            if let Some(first) = proj.recent_runs.first_mut() {
                                if first.id == detail.summary.id && first.cache_metric.is_none() {
                                    first.cache_metric = Some(cm.clone());
                                }
                            }
                        }
                    }
                    self.state.latest_run_details.insert(project_path, detail);
                }
                WorkerEvent::DirectoryPicked { scan, outcome } => match outcome {
                    PickOutcome::Picked(dir) => {
                        if scan {
                            self.state.fleet_loading = true;
                            self.worker.send(WorkerCmd::ScanDirectory(dir));
                        } else {
                            self.worker.send(WorkerCmd::AddProject(dir));
                        }
                    }
                    PickOutcome::Cancelled => {}
                    PickOutcome::Unavailable => {
                        self.state.manual_add_open = true;
                        self.state.manual_is_scan = scan;
                        self.state.push_toast(Toast::info(
                            "未检测到系统目录选择弹窗，请直接输入或粘贴路径",
                        ));
                    }
                },
                WorkerEvent::PoolChanged { config, message } => {
                    self.state.config = *config;
                    self.state.projects.retain(|p| {
                        self.state
                            .config
                            .projects
                            .iter()
                            .any(|e| e.path == p.path)
                    });
                    self.state.push_toast(Toast::info(message));
                }
                WorkerEvent::OnboardFinished { path, result } => {
                    self.state.onboard_busy = false;
                    match *result {
                        Ok(res) => {
                            let msg = if res.dry_run {
                                format!("已完成预览（{}）", res.detected_kind)
                            } else {
                                format!("已写入 {}", res.planned_files.join("、"))
                            };
                            self.state.onboard_preview = Some((path, res));
                            self.state.push_toast(Toast::info(msg));
                        }
                        Err(e) => self.state.push_toast(Toast::error(format!("接入失败：{e}"))),
                    }
                }
                WorkerEvent::OpProgress { op_index, detail } => {
                    let detail = *detail;
                    if let Some(op) = self.state.live_ops.get_mut(op_index) {
                        op.run_id = Some(detail.summary.id);
                        if !detail.summary.url.is_empty() {
                            op.run_url = Some(detail.summary.url.clone());
                        }
                        op.summary = Some(detail.summary.clone());
                        op.detail = Some(detail);
                    }
                }
                WorkerEvent::OpFinished {
                    op_index,
                    project_path,
                    result,
                } => {
                    self.state.dispatch_busy = false;
                    match *result {
                        Ok(res) => {
                            if let Some(op) = self.state.live_ops.get_mut(op_index) {
                                op.active = false;
                                op.run_id = res.run_id;
                                op.run_url = res.run_url.clone();
                                if let Some(sum) = &mut op.summary {
                                    sum.status = res.status;
                                    sum.duration_secs = res.duration_secs;
                                    sum.cache_metric = res.cache_metric.clone();
                                }
                            }
                            if let Some(pulled) = res.pulled {
                                let shots = pulled
                                    .headless_report
                                    .as_ref()
                                    .map(|r| r.all_screenshots.len())
                                    .unwrap_or(0);
                                self.state.pulled_by_project.insert(project_path.clone(), pulled);
                                if shots > 0 {
                                    self.state.select_project(project_path);
                                    self.state.nav = NavSection::Fleet;
                                    self.state.inspector_tab = InspectorTab::Artifacts;
                                }
                            }
                            if res.status.is_failure() {
                                self.state.push_toast(Toast::error(format!(
                                    "任务失败：{}",
                                    res.workflow
                                )));
                            } else {
                                self.state.push_toast(Toast::info(format!(
                                    "任务完成：{}",
                                    res.workflow
                                )));
                            }
                        }
                        Err(e) => {
                            if let Some(op) = self.state.live_ops.get_mut(op_index) {
                                op.active = false;
                                op.note = e.clone();
                            }
                            self.state.push_toast(Toast::error(format!("派发失败：{e}")));
                        }
                    }
                }
                WorkerEvent::RunDetailLoaded { run_id, result } => {
                    if self.state.selected_run_id != Some(run_id) {
                        continue;
                    }
                    self.state.run_detail_loading = false;
                    self.state.log_filter_cache.clear();
                    match *result {
                        Ok(detail) => self.state.run_detail = Some(detail),
                        Err(e) => self.state.push_toast(Toast::error(format!("读取日志失败：{e}"))),
                    }
                }
                WorkerEvent::ArtifactsPulled {
                    project_path,
                    result,
                } => {
                    self.state.pull_busy = false;
                    match *result {
                        Ok(pulled) => {
                            let n = pulled.files.len();
                            self.state.pulled_by_project.insert(project_path, pulled);
                            self.state.inspector_tab = InspectorTab::Artifacts;
                            self.state
                                .push_toast(Toast::info(format!("已拉取 {n} 个产物文件并入库")));
                        }
                        Err(e) => self.state.push_toast(Toast::error(format!("产物拉取失败：{e}"))),
                    }
                }
                WorkerEvent::ArtifactsIndexUpdated { seq, bundles } => {
                    if seq < self.state.artifacts_index_seq {
                        continue;
                    }
                    self.state.artifacts_index_seq = seq;
                    let prev_top = self.state.artifact_bundles.first().map(|b| b.id.clone());
                    let was_following_latest = self.state.selected_bundle_id.is_none()
                        || self.state.selected_bundle_id == prev_top;
                    self.state.set_artifact_bundles(bundles);
                    let new_top = self.state.artifact_bundles.first().map(|b| b.id.clone());
                    if let Some(sel) = &self.state.selected_bundle_id {
                        if !self.state.artifact_bundles.iter().any(|b| &b.id == sel) {
                            self.state.selected_bundle_id = None;
                            self.state.selected_bundle_detail = None;
                            self.state.bundle_detail_loading = false;
                            self.state.bundle_detail_error = None;
                        }
                    }
                    if (was_following_latest && new_top != prev_top)
                        || self.state.selected_bundle_id.is_none()
                    {
                        if let Some(id) = new_top {
                            self.state.select_artifact_bundle(id);
                        }
                    } else if let Some(sel) = self.state.selected_bundle_id.clone() {
                        self.state.bundle_detail_error = None;
                        if self.state.is_viewing_artifacts() {
                            self.state.bundle_detail_seq =
                                self.state.bundle_detail_seq.wrapping_add(1);
                            let seq = self.state.bundle_detail_seq;
                            self.state.bundle_detail_loading = true;
                            self.worker.send(WorkerCmd::LoadBundleDetail { id: sel, seq });
                        } else {
                            self.state.selected_bundle_detail = None;
                            self.state.bundle_detail_loading = false;
                        }
                    }
                }
                WorkerEvent::BundleDetailLoaded { id, seq, result } => {
                    if seq == self.state.bundle_detail_seq
                        && self.state.selected_bundle_id.as_deref() == Some(id.as_str())
                    {
                        self.state.bundle_detail_loading = false;
                        match *result {
                            Ok(Some(detail)) => {
                                self.state.bundle_detail_error = None;
                                self.state.selected_bundle_detail = Some(detail);
                            }
                            Ok(None) => {
                                self.state.selected_bundle_detail = None;
                                self.state.bundle_detail_error =
                                    Some((id, "未找到该产物包的明细文件".to_owned()));
                            }
                            Err(err) => {
                                self.state.selected_bundle_detail = None;
                                self.state.bundle_detail_error = Some((id, err));
                            }
                        }
                    }
                }
                WorkerEvent::ArtifactsPruned(removed) => {
                    self.state.push_toast(Toast::info(if removed > 0 {
                        format!("已清理 {removed} 条失效产物记录")
                    } else {
                        "没有需要清理的失效记录".to_owned()
                    }));
                }
                WorkerEvent::TextPreviewLoaded { path, result } => {
                    if self.state.selected_preview_file.as_ref() == Some(&path) {
                        self.state.text_preview_loading = false;
                        self.state.text_filter_cache.clear();
                        match *result {
                            Ok(preview) => {
                                self.state.text_preview_error = None;
                                self.state.text_preview = Some(preview);
                            }
                            Err(err) => {
                                self.state.text_preview = None;
                                self.state.text_preview_error = Some(err);
                            }
                        }
                    }
                }
                WorkerEvent::ImageDecoded {
                    path,
                    thumb,
                    result,
                } => {
                    if !thumb && self.state.lightbox.is_none() {
                        continue;
                    }
                    let cache = if thumb {
                        &mut self.state.thumbs
                    } else {
                        &mut self.state.images
                    };
                    match result {
                        Ok(img) => cache.insert_decoded(ctx, path, img),
                        Err(e) => cache.insert_failed(path, e),
                    }
                }
                WorkerEvent::ErrorToast(msg) => {
                    self.state.push_toast(Toast::error(msg));
                }
            }
        }
    }

    fn handle_actions(&mut self, ctx: &egui::Context, actions: Vec<UiAction>) {
        for act in actions {
            match act {
                UiAction::RefreshAll => {
                    self.state.fleet_loading = true;
                    self.state.r2_loading = true;
                    self.worker.send(WorkerCmd::RefreshFleet { with_remote: true });
                    self.worker.send(WorkerCmd::RefreshR2 { force: false });
                    self.worker.send(WorkerCmd::RefreshHealth);
                    self.worker.send(WorkerCmd::RefreshArtifacts);
                }
                UiAction::RefreshProject { path, with_remote } => {
                    self.state.refreshing_paths.insert(path.clone(), Instant::now());
                    self.worker
                        .send(WorkerCmd::RefreshProject { path, with_remote });
                }
                UiAction::RefreshR2 { force } => {
                    self.state.r2_loading = true;
                    self.worker.send(WorkerCmd::RefreshR2 { force });
                }
                UiAction::RefreshHealth => {
                    self.worker.send(WorkerCmd::RefreshHealth);
                }
                UiAction::PickDirectory { scan } => {
                    self.worker.send(WorkerCmd::PickDirectory { scan });
                }
                UiAction::AddProject(path) => {
                    self.worker.send(WorkerCmd::AddProject(path));
                }
                UiAction::ScanDirectory(path) => {
                    self.state.fleet_loading = true;
                    self.worker.send(WorkerCmd::ScanDirectory(path));
                }
                UiAction::RemoveProject(path) => {
                    if self.state.selected_project.as_ref() == Some(&path) {
                        self.state.selected_project = None;
                    }
                    self.worker.send(WorkerCmd::RemoveProject(path));
                }
                UiAction::TogglePinProject(path) => {
                    if let Some(entry) =
                        self.state.config.projects.iter_mut().find(|e| e.path == path)
                    {
                        entry.pinned = !entry.pinned;
                    }
                    self.worker.send(WorkerCmd::TogglePinProject(path));
                }
                UiAction::PreviewOnboard(req) | UiAction::ApplyOnboard(req) => {
                    self.state.onboard_busy = true;
                    self.worker.send(WorkerCmd::Onboard(req));
                }
                UiAction::Dispatch(req) => {
                    let op_index = self.state.live_ops.len();
                    self.state.live_ops.push(LiveOpEntry {
                        project_path: req.dir.clone(),
                        workflow: req.workflow.clone().unwrap_or_else(|| {
                            if req.release {
                                "正式发布".to_owned()
                            } else if req.warm {
                                "预热缓存".to_owned()
                            } else {
                                "云端构建".to_owned()
                            }
                        }),
                        run_id: None,
                        run_url: None,
                        summary: None,
                        detail: None,
                        started_at: Instant::now(),
                        active: true,
                        note: "正在派发到 GitHub Actions…".to_owned(),
                    });
                    self.state.dispatch_busy = true;
                    self.state.push_toast(Toast::info("已派发云端任务"));
                    self.worker.send(WorkerCmd::Dispatch {
                        op_index,
                        request: req,
                    });
                }
                UiAction::DispatchHeadless(req) => {
                    let op_index = self.state.live_ops.len();
                    self.state.live_ops.push(LiveOpEntry {
                        project_path: req.dir.clone(),
                        workflow: format!("无头验收（{}）", req.scenarios.join(",")),
                        run_id: None,
                        run_url: None,
                        summary: None,
                        detail: None,
                        started_at: Instant::now(),
                        active: true,
                        note: "正在启动云端无头实机验收…".to_owned(),
                    });
                    self.state.dispatch_busy = true;
                    self.state.push_toast(Toast::info("已启动 MC 无头棚拍"));
                    self.worker.send(WorkerCmd::Headless {
                        op_index,
                        request: req,
                    });
                }
                UiAction::LoadRunDetail {
                    slug,
                    run_id,
                    include_logs,
                } => {
                    self.state.run_detail_loading = true;
                    self.worker.send(WorkerCmd::LoadRunDetail {
                        slug,
                        run_id,
                        include_logs,
                    });
                }
                UiAction::PullArtifacts {
                    dir,
                    run_id,
                    artifact,
                    force,
                } => {
                    self.state.pull_busy = true;
                    self.worker.send(WorkerCmd::PullArtifacts {
                        dir,
                        run_id,
                        artifact,
                        force,
                    });
                }
                UiAction::RefreshArtifacts => {
                    self.worker.send(WorkerCmd::RefreshArtifacts);
                }
                UiAction::LoadBundleDetail(id) => {
                    self.state.bundle_detail_seq = self.state.bundle_detail_seq.wrapping_add(1);
                    let seq = self.state.bundle_detail_seq;
                    self.state.bundle_detail_loading = true;
                    self.state.bundle_detail_error = None;
                    self.worker.send(WorkerCmd::LoadBundleDetail { id, seq });
                }
                UiAction::PruneArtifacts => {
                    self.worker.send(WorkerCmd::PruneArtifacts);
                }
                UiAction::LoadTextPreview { path, max_bytes } => {
                    self.worker.send(WorkerCmd::LoadTextPreview { path, max_bytes });
                }
                UiAction::RequestImage(path) => {
                    self.worker.send(WorkerCmd::DecodeImage { path, thumb: false });
                }
                UiAction::RequestThumb(path) => {
                    self.worker.send(WorkerCmd::DecodeImage { path, thumb: true });
                }
                UiAction::SetHubRoot(path) => {
                    self.worker.send(WorkerCmd::SetHubRoot(path));
                }
                UiAction::ToggleTheme(mode) => {
                    self.state.theme = mode;
                    self.palette = Palette::for_mode(mode);
                    apply_theme(ctx, self.palette);
                    self.worker
                        .send(WorkerCmd::SaveTheme(mode.as_config_str().to_owned()));
                }
                UiAction::CopyText { label, text } => {
                    ctx.copy_text(text);
                    self.state.push_toast(Toast::info(format!("已复制{label}")));
                }
            }
        }
    }

    fn handle_shortcuts_and_drops(&mut self, ctx: &egui::Context, actions: &mut Vec<UiAction>) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .filter(|p| p.is_dir())
                .collect()
        });
        for dir in dropped {
            actions.push(UiAction::AddProject(dir));
        }

        if !ctx.wants_keyboard_input() && self.state.lightbox.is_none() {
            ctx.input(|i| {
                if i.modifiers.matches_exact(Modifiers::CTRL) && i.key_pressed(Key::R) {
                    actions.push(UiAction::RefreshAll);
                }
                if i.key_pressed(Key::Num1) {
                    self.state.nav = NavSection::Monitor;
                } else if i.key_pressed(Key::Num2) {
                    self.state.nav = NavSection::Fleet;
                } else if i.key_pressed(Key::Num3) {
                    self.state.nav = NavSection::Artifacts;
                } else if i.key_pressed(Key::Num4) {
                    self.state.nav = NavSection::Radar;
                } else if i.key_pressed(Key::Num5) {
                    self.state.nav = NavSection::System;
                }
            });
        }
    }

    /// 沉降式 190px 雾蓝侧边栏：无笨重顶栏，弹簧滑行竖条。
    fn show_left_rail(&mut self, ctx: &egui::Context, actions: &mut Vec<UiAction>) {
        let p = self.palette;
        egui::SidePanel::left("stratos_fog_rail")
            .resizable(false)
            .exact_width(190.0)
            .frame(
                Frame::NONE
                    .fill(p.rail)
                    .stroke(Stroke::new(1.0_f32, p.hairline))
                    .inner_margin(Margin::symmetric(14, 22)),
            )
            .show(ctx, |ui| {
                // Brand title (clean Chinese/Latin hierarchy, no neon emblem box!)
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Stratos").size(17.0).color(p.ink));
                        ui.label(RichText::new("云端枢纽").size(11.5).color(p.dim));
                    });
                });

                ui.add_space(24.0);

                let active_ops = self.state.agent_active_ops.len()
                    + self.state.live_ops.iter().filter(|o| o.active).count();
                let nav_items = [
                    (
                        0u64,
                        NavSection::Monitor,
                        Icon::Queue,
                        "总览",
                        if active_ops > 0 { Some(active_ops) } else { None },
                    ),
                    (
                        1u64,
                        NavSection::Fleet,
                        Icon::Fleet,
                        "项目",
                        Some(self.state.projects.len()).filter(|n| *n > 0),
                    ),
                    (
                        2u64,
                        NavSection::Artifacts,
                        Icon::Camera,
                        "产物",
                        Some(self.state.artifact_bundles.len()).filter(|n| *n > 0),
                    ),
                    (3u64, NavSection::Radar, Icon::Radar, "存储", None),
                    (4u64, NavSection::System, Icon::Shield, "设置", None),
                ];

                let active_bar_slot = ui.painter().add(egui::Shape::Noop);
                let mut active_target: Option<(u64, egui::Rect)> = None;

                for (key, sec, icon, title, badge) in nav_items {
                    let active = self.state.nav == sec;
                    let (rect, resp) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
                    let hover = hover_amount(ui, resp.id.with("nav_h"), !active && resp.hovered());

                    if active {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::same(R), p.wash);
                        active_target = Some((key, rect));
                    } else if hover > 0.01 {
                        ui.painter().rect_filled(
                            rect,
                            CornerRadius::same(R),
                            Palette::tint(p.wash, 0.65 * hover),
                        );
                    }

                    let inner = rect.shrink2(vec2(12.0, 0.0));
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(inner), |ui| {
                        ui.horizontal_centered(|ui| {
                            let ic_col = if active { p.accent } else { mix(p.dim, p.ink, hover) };
                            let tx_col = if active { p.ink } else { mix(p.sub, p.ink, hover) };
                            inline_icon(ui, icon, 14.0, ic_col);
                            ui.add_space(4.0);
                            ui.label(RichText::new(title).size(14.0).color(tx_col));
                            if let Some(n) = badge {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(n.to_string())
                                            .monospace()
                                            .size(11.5)
                                            .color(if sec == NavSection::Monitor && active_ops > 0 {
                                                p.accent
                                            } else {
                                                p.dim
                                            }),
                                    );
                                });
                            }
                        });
                    });

                    if resp.clicked() {
                        self.state.nav = sec;
                    }
                    ui.add_space(2.0);
                }

                // Spring-gliding 2.5px fog-blue active indicator bar!
                if let Some((key, target)) = active_target {
                    let bar_goal = egui::Rect::from_center_size(
                        pos2(target.left() + 3.0, target.center().y),
                        vec2(2.5, 18.0),
                    );
                    let spring_rect = spring_rect_on_key(
                        ctx,
                        egui::Id::new("stratos_nav_bar_spring"),
                        key,
                        bar_goal,
                    );
                    ui.painter().set(
                        active_bar_slot,
                        egui::epaint::RectShape::filled(spring_rect, 2.0, p.accent),
                    );
                }

                // Quiet bottom rail footer: compact R2 micro-bar + account + theme switch
                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    ui.horizontal(|ui| {
                        let theme_lbl = match self.state.theme {
                            ThemeMode::Dark => "浅色",
                            ThemeMode::Light => "深色",
                        };
                        if text_button(ui, p, theme_lbl, true).clicked() {
                            actions.push(UiAction::ToggleTheme(self.state.theme.toggle()));
                        }
                        if text_button(ui, p, "路径", true)
                            .on_hover_text("手动输入本地项目路径")
                            .clicked()
                        {
                            self.state.manual_add_open = true;
                            self.state.manual_is_scan = false;
                        }
                    });

                    ui.add_space(8.0);
                    hairline_h(ui, p);
                    ui.add_space(10.0);

                    if let Some(h) = &self.state.health {
                        if let Some(acct) = &h.gh_account {
                            ui.label(
                                RichText::new(format!("GitHub · {acct}"))
                                    .size(11.5)
                                    .color(p.dim),
                            );
                            ui.add_space(6.0);
                        }
                    }

                    // Quiet clickable R2 micro-gauge inside the rail footer
                    if let Some(r2) = &self.state.r2_report {
                        if r2.bucket_configured {
                            let quota = r2.quota_bytes.max(1) as f32;
                            let segs: Vec<BarSegment> = r2
                                .prefixes
                                .iter()
                                .map(|pref| BarSegment {
                                    frac: pref.bytes as f32 / quota,
                                    color: p.prefix_tone(&pref.prefix),
                                    label: pref.label.clone(),
                                    detail: fmt_bytes(pref.bytes),
                                })
                                .collect();
                            if thin_segmented_bar(ui, p, ui.available_width(), 3.5, &segs).clicked()
                            {
                                self.state.nav = NavSection::Radar;
                            }
                            ui.add_space(4.0);
                            if ui
                                .add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "R2  {} / {}",
                                            fmt_bytes(r2.total_bytes),
                                            fmt_bytes(r2.quota_bytes)
                                        ))
                                        .monospace()
                                        .size(11.0)
                                        .color(p.dim),
                                    )
                                    .sense(Sense::click()),
                                )
                                .clicked()
                            {
                                self.state.nav = NavSection::Radar;
                            }
                        }
                    }
                });
            });
    }

    fn show_manual_add_dialog(&mut self, ctx: &egui::Context, actions: &mut Vec<UiAction>) {
        if !self.state.manual_add_open {
            return;
        }
        let p = self.palette;
        let mut open = self.state.manual_add_open;
        egui::Window::new("添加本地目录")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_min_width(400.0);
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.state.manual_is_scan, false, "添加单个项目");
                    ui.radio_value(&mut self.state.manual_is_scan, true, "跟踪目录下全部仓库");
                });
                ui.add_space(10.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.state.manual_path_input)
                        .hint_text("/path/to/repo")
                        .desired_width(380.0),
                );
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let valid = !self.state.manual_path_input.trim().is_empty();
                    if primary_button(ui, p, None, "确认", valid).clicked() {
                        let path = PathBuf::from(self.state.manual_path_input.trim());
                        if self.state.manual_is_scan {
                            actions.push(UiAction::ScanDirectory(path));
                        } else {
                            actions.push(UiAction::AddProject(path));
                        }
                        self.state.manual_path_input.clear();
                        self.state.manual_add_open = false;
                    }
                    if secondary_button(ui, p, None, "取消", true).clicked() {
                        self.state.manual_add_open = false;
                    }
                });
            });
        if !open {
            self.state.manual_add_open = false;
        }
    }

    fn show_drag_overlay(&self, ctx: &egui::Context) {
        if ctx.input(|i| i.raw.hovered_files.is_empty()) {
            return;
        }
        let p = self.palette;
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("drag_drop_overlay"))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::ZERO)
            .show(ctx, |ui| {
                ui.painter()
                    .rect_filled(screen, 0.0, Color32::from_black_alpha(150));
                let bx = egui::Rect::from_center_size(screen.center(), vec2(380.0, 100.0));
                ui.painter()
                    .rect_filled(bx, CornerRadius::same(R_CARD), p.surface);
                ui.painter().rect_stroke(
                    bx,
                    CornerRadius::same(R_CARD),
                    Stroke::new(1.5_f32, p.accent),
                    egui::StrokeKind::Inside,
                );
                ui.painter().text(
                    bx.center(),
                    Align2::CENTER_CENTER,
                    "松开即可将目录加入 Stratos",
                    egui::FontId::proportional(15.0),
                    p.ink,
                );
            });
    }

    fn show_toasts(&mut self, ctx: &egui::Context) {
        self.state.toasts.retain(|t| !t.is_expired());
        if self.state.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));

        let p = self.palette;
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("stratos_toasts"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos2(
                screen.right() - 340.0,
                screen.bottom() - 24.0 - self.state.toasts.len() as f32 * 44.0,
            ))
            .show(ctx, |ui| {
                ui.set_width(316.0);
                for toast in &self.state.toasts {
                    let col = if toast.is_error { p.danger } else { p.ink };
                    Frame::NONE
                        .fill(p.surface)
                        .stroke(Stroke::new(1.0_f32, p.hairline))
                        .corner_radius(CornerRadius::same(R))
                        .inner_margin(Margin::symmetric(14, 9))
                        .show(ui, |ui| {
                            ui.label(RichText::new(&toast.message).color(col).size(12.5));
                        });
                    ui.add_space(6.0);
                }
            });
    }
}

impl eframe::App for StratosApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events(ctx);

        let mut actions = Vec::new();
        self.handle_shortcuts_and_drops(ctx, &mut actions);

        let p = self.palette;

        // 1. 沉降式左侧导航栏（完全取消笨重顶栏！）
        self.show_left_rail(ctx, &mut actions);

        // 2. 通透主画布（左右 34px 呼吸留白）
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(p.bg).inner_margin(Margin {
                left: 34,
                right: 34,
                top: 26,
                bottom: 22,
            }))
            .show(ctx, |ui| match self.state.nav {
                NavSection::Monitor => monitor::show_monitor(ui, &mut self.state, p, &mut actions),
                NavSection::Fleet => fleet::show_fleet_page(ui, &mut self.state, p, &mut actions),
                NavSection::Artifacts => {
                    artifacts::show_artifacts_page(ui, &mut self.state, p, &mut actions)
                }
                NavSection::Radar => radar::show_radar(ui, &mut self.state, p, &mut actions),
                NavSection::System => system::show_system(
                    ui,
                    &mut self.state,
                    p,
                    StratosEngine::agent_snippet(),
                    &mut actions,
                ),
            });

        self.show_manual_add_dialog(ctx, &mut actions);
        inspector::show_lightbox(ctx, &mut self.state, p, &mut actions);
        self.show_drag_overlay(ctx);
        self.show_toasts(ctx);

        if self.state.is_viewing_artifacts() && !self.state.bundle_detail_loading {
            if let Some(id) = self.state.selected_bundle_id.as_deref() {
                let already_loaded = self
                    .state
                    .selected_bundle_detail
                    .as_ref()
                    .is_some_and(|d| d.id == id);
                let has_error = self
                    .state
                    .bundle_detail_error
                    .as_ref()
                    .is_some_and(|(eid, _)| eid == id);
                if !already_loaded && !has_error {
                    actions.push(UiAction::LoadBundleDetail(id.to_owned()));
                }
            }
        }

        if !actions.is_empty() {
            self.handle_actions(ctx, actions);
        }
    }
}

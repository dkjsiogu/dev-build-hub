use crate::widgets::pick_directory_native;
use crossbeam_channel::Sender;
use egui::ColorImage;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use stratos_core::{
    activity::{self, ActiveAgentOp, AgentEvent},
    artifacts, config,
    model::{
        ArtifactBundle, ArtifactTextPreview, DispatchRequest, DispatchResult, HeadlessRequest,
        HubHealth, OnboardRequest, OnboardResult, ProjectSnapshot, PullResult, R2UsageReport,
        RunDetail, StratosConfig,
    },
    StratosEngine,
};
use tokio::sync::mpsc;

#[derive(Debug)]
pub enum WorkerCmd {
    Boot,
    RefreshFleet {
        with_remote: bool,
    },
    RefreshProject {
        path: PathBuf,
        with_remote: bool,
    },
    RefreshR2 {
        force: bool,
    },
    RefreshHealth,
    PickDirectory {
        scan: bool,
    },
    AddProject(PathBuf),
    ScanDirectory(PathBuf),
    RemoveProject(PathBuf),
    Onboard(OnboardRequest),
    Dispatch {
        op_index: usize,
        request: DispatchRequest,
    },
    Headless {
        op_index: usize,
        request: HeadlessRequest,
    },
    LoadRunDetail {
        slug: String,
        run_id: u64,
        include_logs: bool,
    },
    PullArtifacts {
        dir: PathBuf,
        run_id: Option<u64>,
        artifact: Option<String>,
    },
    RefreshArtifacts,
    PruneArtifacts,
    LoadTextPreview {
        path: PathBuf,
        max_bytes: usize,
    },
    DecodeImage {
        path: PathBuf,
        thumb: bool,
    },
    SetHubRoot(PathBuf),
    SaveTheme(String),
}

pub enum WorkerEvent {
    ConfigUpdated(Box<StratosConfig>),
    HealthLoaded(Box<HubHealth>),
    R2Loaded(Box<Result<R2UsageReport, String>>),
    FleetLoaded {
        snapshots: Vec<ProjectSnapshot>,
        is_final: bool,
    },
    FleetRemoteDone,
    ProjectLoaded(Box<Result<ProjectSnapshot, String>>),
    LatestRunMetaLoaded {
        project_path: PathBuf,
        detail: Box<RunDetail>,
    },
    AgentActivityUpdated {
        active_ops: Vec<ActiveAgentOp>,
        events: Vec<AgentEvent>,
    },
    DirectoryPicked {
        scan: bool,
        path: Option<PathBuf>,
    },
    PoolChanged {
        config: Box<StratosConfig>,
        message: String,
    },
    OnboardFinished {
        path: PathBuf,
        result: Box<Result<OnboardResult, String>>,
    },
    OpProgress {
        op_index: usize,
        detail: Box<RunDetail>,
    },
    OpFinished {
        op_index: usize,
        project_path: PathBuf,
        result: Box<Result<DispatchResult, String>>,
    },
    RunDetailLoaded(Box<Result<RunDetail, String>>),
    ArtifactsPulled {
        project_path: PathBuf,
        result: Box<Result<PullResult, String>>,
    },
    ArtifactsIndexUpdated(Vec<ArtifactBundle>),
    ArtifactsPruned(usize),
    TextPreviewLoaded {
        path: PathBuf,
        result: Box<Result<ArtifactTextPreview, String>>,
    },
    ImageDecoded {
        path: PathBuf,
        thumb: bool,
        result: Result<ColorImage, String>,
    },
    ErrorToast(String),
}

pub struct WorkerBridge {
    tx: mpsc::UnboundedSender<WorkerCmd>,
}

impl WorkerBridge {
    pub fn spawn(
        ctx: egui::Context,
        events_tx: Sender<WorkerEvent>,
        initial_config: StratosConfig,
    ) -> Self {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<WorkerCmd>();
        let watch_cmd_tx = cmd_tx.clone();

        std::thread::Builder::new()
            .name("stratos-runtime".to_owned())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(4)
                    .enable_all()
                    .build()
                    .expect("failed to start stratos tokio runtime");

                rt.block_on(async move {
                    let mut engine = StratosEngine::new(initial_config)
                        .unwrap_or_else(|_| StratosEngine::new(StratosConfig::default()).expect("default engine"));

                    // Lightweight 1-second mtime watcher: ~0% CPU idle, instant sync when any AI Agent runs `stratos`!
                    {
                        let tx_watch = events_tx.clone();
                        let ctx_watch = ctx.clone();
                        let cmd_reload = watch_cmd_tx.clone();
                        tokio::spawn(async move {
                            let ops_p = activity::ops_path().ok();
                            let ev_p = activity::events_path().ok();
                            let cfg_p = config::config_path().ok();
                            let art_p = artifacts::index_path().ok();

                            let mut last_ops_m = ops_p.as_deref().and_then(file_mtime);
                            let mut last_ev_m = ev_p.as_deref().and_then(file_mtime);
                            let mut last_cfg_m = cfg_p.as_deref().and_then(file_mtime);
                            let mut last_art_m = art_p.as_deref().and_then(file_mtime);
                            let mut tick_count: u64 = 0;

                            // Initial immediate emission so secondary monitor populates on frame 1
                            let init_ops = activity::read_active_ops();
                            let init_ev = activity::read_recent_events(80);
                            let init_art = artifacts::list_bundles(None);
                            let mut last_ev_id = init_ev.first().map(|e| e.id.clone());
                            let _ = tx_watch.send(WorkerEvent::AgentActivityUpdated {
                                active_ops: init_ops,
                                events: init_ev,
                            });
                            let _ = tx_watch.send(WorkerEvent::ArtifactsIndexUpdated(init_art));
                            ctx_watch.request_repaint();

                            let mut interval = tokio::time::interval(Duration::from_secs(1));
                            loop {
                                interval.tick().await;
                                tick_count += 1;

                                let cur_ops_m = ops_p.as_deref().and_then(file_mtime);
                                let cur_ev_m = ev_p.as_deref().and_then(file_mtime);
                                let cur_cfg_m = cfg_p.as_deref().and_then(file_mtime);
                                let cur_art_m = art_p.as_deref().and_then(file_mtime);

                                let activity_changed = cur_ops_m != last_ops_m || cur_ev_m != last_ev_m;
                                let config_changed = cur_cfg_m != last_cfg_m;
                                let artifacts_changed = cur_art_m != last_art_m;

                                if artifacts_changed {
                                    last_art_m = cur_art_m;
                                    let bundles = artifacts::list_bundles(None);
                                    let _ = tx_watch.send(WorkerEvent::ArtifactsIndexUpdated(bundles));
                                    ctx_watch.request_repaint();
                                }

                                if activity_changed {
                                    last_ops_m = cur_ops_m;
                                    last_ev_m = cur_ev_m;
                                    let ops = activity::read_active_ops();
                                    let events = activity::read_recent_events(80);
                                    let newest_ev = events.first().cloned();
                                    let newest_id = newest_ev.as_ref().map(|e| e.id.clone());

                                    let _ = tx_watch.send(WorkerEvent::AgentActivityUpdated {
                                        active_ops: ops,
                                        events,
                                    });
                                    ctx_watch.request_repaint();

                                    // When a new Agent event completes on a repo, auto-refresh that repo's live snapshot!
                                    if newest_id != last_ev_id {
                                        last_ev_id = newest_id;
                                        if let Some(ev) = newest_ev {
                                            if let Some(path) = ev.project_path {
                                                let _ = cmd_reload.send(WorkerCmd::RefreshProject {
                                                    path,
                                                    with_remote: true,
                                                });
                                            }
                                        }
                                    }
                                }

                                if config_changed {
                                    last_cfg_m = cur_cfg_m;
                                    // An external Agent touched a new repo into config.json -> reload pool immediately!
                                    let _ = cmd_reload.send(WorkerCmd::RefreshFleet { with_remote: true });
                                } else if tick_count.is_multiple_of(30) {
                                    // Gentle 30-second heartbeat to prune stale ops & keep secondary monitor current
                                    let ops = activity::read_active_ops();
                                    let events = activity::read_recent_events(80);
                                    let _ = tx_watch.send(WorkerEvent::AgentActivityUpdated {
                                        active_ops: ops,
                                        events,
                                    });
                                    ctx_watch.request_repaint();
                                }
                            }
                        });
                    }

                    let emit = |ev: WorkerEvent| {
                        let _ = events_tx.send(ev);
                        ctx.request_repaint();
                    };

                    while let Some(cmd) = cmd_rx.recv().await {
                        match cmd {
                            WorkerCmd::Boot => {
                                // 0) Quietly auto-discover new repos under remembered scan_roots
                                let mut cfg = engine.config.clone();
                                if !cfg.scan_roots.is_empty() {
                                    let added = config::sync_scan_roots(&mut cfg, 2);
                                    if added > 0 {
                                        let _ = config::save_config(&cfg);
                                        if let Ok(new_eng) = StratosEngine::new(cfg.clone()) {
                                            engine = new_eng;
                                        }
                                        emit(WorkerEvent::PoolChanged {
                                            config: Box::new(cfg),
                                            message: format!("已自动发现 {added} 个新仓库"),
                                        });
                                    }
                                }

                                // 1) Instant local-only snapshot (<20ms) + progressive per-project remote & run telemetry hydration
                                spawn_fleet_hydration(
                                    engine.clone(),
                                    true,
                                    events_tx.clone(),
                                    ctx.clone(),
                                );

                                // Concurrent health check
                                let e_health = engine.clone();
                                let tx2 = events_tx.clone();
                                let ctx2 = ctx.clone();
                                tokio::spawn(async move {
                                    let h = e_health.health_check().await;
                                    let _ = tx2.send(WorkerEvent::HealthLoaded(Box::new(h)));
                                    ctx2.request_repaint();
                                });

                                // Concurrent R2 usage (respects 5-min TTL disk cache)
                                let e_r2 = engine.clone();
                                let tx3 = events_tx.clone();
                                let ctx3 = ctx.clone();
                                tokio::spawn(async move {
                                    let res = e_r2.r2_usage(false).await.map_err(|e| format!("{e:#}"));
                                    let _ = tx3.send(WorkerEvent::R2Loaded(Box::new(res)));
                                    ctx3.request_repaint();
                                });
                            }
                            WorkerCmd::RefreshFleet { with_remote } => {
                                // Always re-read config.json from disk first so projects auto-added by external AI Agents appear immediately!
                                let mut cfg = config::load_config().unwrap_or_else(|_| engine.config.clone());
                                if !cfg.scan_roots.is_empty() && config::sync_scan_roots(&mut cfg, 2) > 0 {
                                    let _ = config::save_config(&cfg);
                                }
                                if let Ok(new_eng) = StratosEngine::new(cfg.clone()) {
                                    engine = new_eng;
                                }
                                emit(WorkerEvent::ConfigUpdated(Box::new(cfg)));
                                spawn_fleet_hydration(
                                    engine.clone(),
                                    with_remote,
                                    events_tx.clone(),
                                    ctx.clone(),
                                );
                            }
                            WorkerCmd::RefreshProject { path, with_remote } => {
                                let e = engine.clone();
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::spawn(async move {
                                    let res = e
                                        .inspect_project(&path, with_remote)
                                        .await
                                        .map_err(|err| format!("{err:#}"));
                                    if let Ok(snap) = &res {
                                        if with_remote {
                                            spawn_latest_run_telemetry(&e, snap, &tx, &c);
                                        }
                                    }
                                    let _ = tx.send(WorkerEvent::ProjectLoaded(Box::new(res)));
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::RefreshR2 { force } => {
                                let e = engine.clone();
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::spawn(async move {
                                    let res = e.r2_usage(force).await.map_err(|err| format!("{err:#}"));
                                    let _ = tx.send(WorkerEvent::R2Loaded(Box::new(res)));
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::RefreshHealth => {
                                let e = engine.clone();
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::spawn(async move {
                                    let h = e.health_check().await;
                                    let _ = tx.send(WorkerEvent::HealthLoaded(Box::new(h)));
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::PickDirectory { scan } => {
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::task::spawn_blocking(move || {
                                    let title = if scan {
                                        "STRATOS — 选择要批量扫描的工作目录"
                                    } else {
                                        "STRATOS — 选择本地项目仓库目录"
                                    };
                                    let picked = pick_directory_native(title);
                                    let _ = tx.send(WorkerEvent::DirectoryPicked {
                                        scan,
                                        path: picked,
                                    });
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::AddProject(path) => {
                                let mut cfg = engine.config.clone();
                                match config::add_project(&mut cfg, &path, None) {
                                    Ok(added) => {
                                        if let Err(err) = config::save_config(&cfg) {
                                            emit(WorkerEvent::ErrorToast(format!("保存配置失败: {err:#}")));
                                            continue;
                                        }
                                        if let Ok(new_eng) = StratosEngine::new(cfg.clone()) {
                                            engine = new_eng;
                                        }
                                        emit(WorkerEvent::PoolChanged {
                                            config: Box::new(cfg),
                                            message: if added {
                                                format!("已加入项目池：{}", path.display())
                                            } else {
                                                "该项目已在项目池中".to_owned()
                                            },
                                        });
                                        let e = engine.clone();
                                        let tx = events_tx.clone();
                                        let c = ctx.clone();
                                        tokio::spawn(async move {
                                            let res = e
                                                .inspect_project(&path, true)
                                                .await
                                                .map_err(|err| format!("{err:#}"));
                                            if let Ok(snap) = &res {
                                                spawn_latest_run_telemetry(&e, snap, &tx, &c);
                                            }
                                            let _ = tx.send(WorkerEvent::ProjectLoaded(Box::new(res)));
                                            c.request_repaint();
                                        });
                                    }
                                    Err(err) => {
                                        emit(WorkerEvent::ErrorToast(format!("添加项目失败: {err:#}")));
                                    }
                                }
                            }
                            WorkerCmd::ScanDirectory(root) => {
                                let mut cfg = engine.config.clone();
                                let scan_res = tokio::task::spawn_blocking({
                                    let r = root.clone();
                                    move || config::scan_directory(&r, 2)
                                })
                                .await;
                                match scan_res {
                                    Ok(Ok(found)) => {
                                        let mut added = 0usize;
                                        for dir in &found {
                                            if config::add_project(&mut cfg, dir, None).unwrap_or(false) {
                                                added += 1;
                                            }
                                        }
                                        if !cfg.scan_roots.contains(&root) {
                                            cfg.scan_roots.push(root.clone());
                                        }
                                        if let Err(err) = config::save_config(&cfg) {
                                            emit(WorkerEvent::ErrorToast(format!("保存配置失败: {err:#}")));
                                            continue;
                                        }
                                        if let Ok(new_eng) = StratosEngine::new(cfg.clone()) {
                                            engine = new_eng;
                                        }
                                        emit(WorkerEvent::PoolChanged {
                                            config: Box::new(cfg),
                                            message: format!(
                                                "扫描完成：发现 {} 个仓库，新增 {} 个",
                                                found.len(),
                                                added
                                            ),
                                        });
                                        spawn_fleet_hydration(
                                            engine.clone(),
                                            true,
                                            events_tx.clone(),
                                            ctx.clone(),
                                        );
                                    }
                                    Ok(Err(err)) => {
                                        emit(WorkerEvent::ErrorToast(format!("扫描失败: {err:#}")));
                                    }
                                    Err(err) => {
                                        emit(WorkerEvent::ErrorToast(format!("扫描任务异常: {err}")));
                                    }
                                }
                            }
                            WorkerCmd::RemoveProject(path) => {
                                let mut cfg = engine.config.clone();
                                if config::remove_project(&mut cfg, &path) {
                                    config::ignore_project(&mut cfg, &path);
                                    let _ = config::save_config(&cfg);
                                    if let Ok(new_eng) = StratosEngine::new(cfg.clone()) {
                                        engine = new_eng;
                                    }
                                    emit(WorkerEvent::PoolChanged {
                                        config: Box::new(cfg),
                                        message: "已从项目池移除（后续自动扫描将忽略）".to_owned(),
                                    });
                                }
                            }
                            WorkerCmd::Onboard(req) => {
                                let e = engine.clone();
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                let dir = req.dir.clone();
                                let was_apply = !req.dry_run;
                                tokio::spawn(async move {
                                    let res = e.onboard(req).await.map_err(|err| format!("{err:#}"));
                                    let ok = res.as_ref().is_ok_and(|r| r.success);
                                    let _ = tx.send(WorkerEvent::OnboardFinished {
                                        path: dir.clone(),
                                        result: Box::new(res),
                                    });
                                    c.request_repaint();
                                    if was_apply && ok {
                                        if let Ok(snap) = e.inspect_project(&dir, true).await {
                                            let _ = tx.send(WorkerEvent::ProjectLoaded(Box::new(Ok(snap))));
                                            c.request_repaint();
                                        }
                                    }
                                });
                            }
                            WorkerCmd::Dispatch { op_index, request } => {
                                let e = engine.clone();
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                let dir = request.dir.clone();
                                tokio::spawn(async move {
                                    let tx_cb = tx.clone();
                                    let c_cb = c.clone();
                                    let res = e
                                        .dispatch_and_optionally_watch(request, |detail| {
                                            let _ = tx_cb.send(WorkerEvent::OpProgress {
                                                op_index,
                                                detail: Box::new(detail.clone()),
                                            });
                                            c_cb.request_repaint();
                                        })
                                        .await
                                        .map_err(|err| format!("{err:#}"));
                                    let _ = tx.send(WorkerEvent::OpFinished {
                                        op_index,
                                        project_path: dir.clone(),
                                        result: Box::new(res),
                                    });
                                    c.request_repaint();
                                    if let Ok(snap) = e.inspect_project(&dir, true).await {
                                        spawn_latest_run_telemetry(&e, &snap, &tx, &c);
                                        let _ = tx.send(WorkerEvent::ProjectLoaded(Box::new(Ok(snap))));
                                        c.request_repaint();
                                    }
                                });
                            }
                            WorkerCmd::Headless { op_index, mut request } => {
                                let e = engine.clone();
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                let dir = request.dir.clone();
                                // Default auto-pull into canonical Stratos artifact vault so screenshots & reports are immediately indexed
                                if request.pull_dir.is_none() {
                                    if let Ok(vault_dir) = e.default_pull_dir(&dir, 0) {
                                        request.pull_dir = Some(vault_dir);
                                    }
                                }
                                tokio::spawn(async move {
                                    let tx_cb = tx.clone();
                                    let c_cb = c.clone();
                                    let res = e
                                        .headless_verify(request, |detail| {
                                            let _ = tx_cb.send(WorkerEvent::OpProgress {
                                                op_index,
                                                detail: Box::new(detail.clone()),
                                            });
                                            c_cb.request_repaint();
                                        })
                                        .await
                                        .map_err(|err| format!("{err:#}"));
                                    let _ = tx.send(WorkerEvent::OpFinished {
                                        op_index,
                                        project_path: dir.clone(),
                                        result: Box::new(res),
                                    });
                                    let _ = tx.send(WorkerEvent::ArtifactsIndexUpdated(
                                        artifacts::list_bundles(None),
                                    ));
                                    c.request_repaint();
                                    if let Ok(snap) = e.inspect_project(&dir, true).await {
                                        spawn_latest_run_telemetry(&e, &snap, &tx, &c);
                                        let _ = tx.send(WorkerEvent::ProjectLoaded(Box::new(Ok(snap))));
                                        c.request_repaint();
                                    }
                                });
                            }
                            WorkerCmd::LoadRunDetail {
                                slug,
                                run_id,
                                include_logs,
                            } => {
                                let e = engine.clone();
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::spawn(async move {
                                    let res = e
                                        .fetch_run_detail(&slug, run_id, include_logs)
                                        .await
                                        .map_err(|err| format!("{err:#}"));
                                    let _ = tx.send(WorkerEvent::RunDetailLoaded(Box::new(res)));
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::PullArtifacts {
                                dir,
                                run_id,
                                artifact,
                            } => {
                                let e = engine.clone();
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::spawn(async move {
                                    let resolved_id = match run_id {
                                        Some(id) => Ok(id),
                                        None => e.latest_run_id(&dir, true).await,
                                    };
                                    let res = match resolved_id {
                                        Ok(id) => {
                                            let out_dir = e
                                                .default_pull_dir(&dir, id)
                                                .unwrap_or_else(|_| {
                                                    PathBuf::from("/tmp/stratos-artifacts")
                                                        .join(format!("run-{id}"))
                                                });
                                            e.pull_artifacts(&dir, Some(id), artifact.as_deref(), &out_dir)
                                                .await
                                                .map_err(|err| format!("{err:#}"))
                                        }
                                        Err(err) => Err(format!("{err:#}")),
                                    };
                                    let _ = tx.send(WorkerEvent::ArtifactsPulled {
                                        project_path: dir,
                                        result: Box::new(res),
                                    });
                                    let _ = tx.send(WorkerEvent::ArtifactsIndexUpdated(
                                        artifacts::list_bundles(None),
                                    ));
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::RefreshArtifacts => {
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::task::spawn_blocking(move || {
                                    let bundles = artifacts::list_bundles(None);
                                    let _ = tx.send(WorkerEvent::ArtifactsIndexUpdated(bundles));
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::PruneArtifacts => {
                                let e = engine.clone();
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::task::spawn_blocking(move || {
                                    match e.prune_artifact_bundles() {
                                        Ok(removed) => {
                                            let _ = tx.send(WorkerEvent::ArtifactsPruned(removed));
                                            let _ = tx.send(WorkerEvent::ArtifactsIndexUpdated(
                                                artifacts::list_bundles(None),
                                            ));
                                        }
                                        Err(err) => {
                                            let _ = tx.send(WorkerEvent::ErrorToast(format!(
                                                "清理索引失败: {err:#}"
                                            )));
                                        }
                                    }
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::LoadTextPreview { path, max_bytes } => {
                                let e = engine.clone();
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::task::spawn_blocking(move || {
                                    let res = e
                                        .read_artifact_preview(&path, max_bytes)
                                        .map_err(|err| format!("{err:#}"));
                                    let _ = tx.send(WorkerEvent::TextPreviewLoaded {
                                        path,
                                        result: Box::new(res),
                                    });
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::DecodeImage { path, thumb } => {
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::task::spawn_blocking(move || {
                                    let res = decode_image_file(&path, thumb);
                                    let _ = tx.send(WorkerEvent::ImageDecoded {
                                        path,
                                        thumb,
                                        result: res,
                                    });
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::SetHubRoot(path) => {
                                if !config::is_hub_root(&path) {
                                    emit(WorkerEvent::ErrorToast(format!(
                                        "无效的 dev-build-hub 目录（缺少 tools/onboard.sh）：{}",
                                        path.display()
                                    )));
                                    continue;
                                }
                                let mut cfg = engine.config.clone();
                                cfg.hub_root = Some(path.canonicalize().unwrap_or(path));
                                if let Err(err) = config::save_config(&cfg) {
                                    emit(WorkerEvent::ErrorToast(format!("保存配置失败: {err:#}")));
                                    continue;
                                }
                                if let Ok(new_eng) = StratosEngine::new(cfg.clone()) {
                                    engine = new_eng;
                                }
                                emit(WorkerEvent::ConfigUpdated(Box::new(cfg)));
                                let e = engine.clone();
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::spawn(async move {
                                    let h = e.health_check().await;
                                    let _ = tx.send(WorkerEvent::HealthLoaded(Box::new(h)));
                                    let r2 = e.r2_usage(false).await.map_err(|err| format!("{err:#}"));
                                    let _ = tx.send(WorkerEvent::R2Loaded(Box::new(r2)));
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::SaveTheme(theme_str) => {
                                let mut cfg = engine.config.clone();
                                cfg.theme = Some(theme_str);
                                let _ = config::save_config(&cfg);
                                engine.config = cfg;
                            }
                        }
                    }
                });
            })
            .expect("failed to spawn stratos worker thread");

        Self { tx: cmd_tx }
    }

    pub fn send(&self, cmd: WorkerCmd) {
        let _ = self.tx.send(cmd);
    }
}

fn file_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

fn spawn_latest_run_telemetry(
    engine: &StratosEngine,
    snap: &ProjectSnapshot,
    tx: &Sender<WorkerEvent>,
    ctx: &egui::Context,
) {
    let (Some(slug), Some(run)) = (&snap.git.remote_slug, snap.recent_runs.first()) else {
        return;
    };
    let e = engine.clone();
    let slug = slug.clone();
    let run_id = run.id;
    let project_path = snap.path.clone();
    let tx = tx.clone();
    let ctx = ctx.clone();
    tokio::spawn(async move {
        if let Ok(detail) = e.fetch_run_telemetry(&slug, run_id).await {
            let _ = tx.send(WorkerEvent::LatestRunMetaLoaded {
                project_path,
                detail: Box::new(detail),
            });
            ctx.request_repaint();
        }
    });
}

fn spawn_fleet_hydration(
    engine: StratosEngine,
    with_remote: bool,
    tx: Sender<WorkerEvent>,
    ctx: egui::Context,
) {
    tokio::spawn(async move {
        let local = engine.inspect_pool(false).await;
        let _ = tx.send(WorkerEvent::FleetLoaded {
            snapshots: local,
            is_final: !with_remote,
        });
        ctx.request_repaint();

        if !with_remote {
            return;
        }

        let mut tasks = tokio::task::JoinSet::new();
        for entry in engine.config.projects.clone() {
            let e = engine.clone();
            let tx_p = tx.clone();
            let ctx_p = ctx.clone();
            tasks.spawn(async move {
                if let Ok(mut snap) = e.inspect_project(&entry.path, true).await {
                    if let Some(label) = entry.label {
                        snap.name = label;
                    }
                    spawn_latest_run_telemetry(&e, &snap, &tx_p, &ctx_p);
                    let _ = tx_p.send(WorkerEvent::ProjectLoaded(Box::new(Ok(snap))));
                    ctx_p.request_repaint();
                }
            });
        }
        while tasks.join_next().await.is_some() {}
        let _ = tx.send(WorkerEvent::FleetRemoteDone);
        ctx.request_repaint();
    });
}

fn decode_image_file(path: &PathBuf, thumb: bool) -> Result<ColorImage, String> {
    let mut img = image::open(path).map_err(|e| format!("解码失败: {e}"))?;
    if thumb && (img.width() > 420 || img.height() > 260) {
        img = img.thumbnail(420, 260);
    }
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

use crate::widgets::{pick_directory_native, PickOutcome};
use crossbeam_channel::Sender;
use egui::ColorImage;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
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
use tokio::sync::{mpsc, Semaphore};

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
    TogglePinProject(PathBuf),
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
        force: bool,
    },
    RefreshArtifacts,
    LoadBundleDetail {
        id: String,
        seq: u64,
    },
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
        generation: u64,
    },
    FleetRemoteDone {
        generation: u64,
    },
    ProjectLoaded {
        path: PathBuf,
        result: Box<Result<ProjectSnapshot, String>>,
        generation: u64,
    },
    FocusWindow,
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
        outcome: PickOutcome,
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
    RunDetailLoaded {
        run_id: u64,
        result: Box<Result<RunDetail, String>>,
    },
    ArtifactsPulled {
        project_path: PathBuf,
        result: Box<Result<PullResult, String>>,
    },
    ArtifactsIndexUpdated {
        seq: u64,
        bundles: Vec<ArtifactBundle>,
    },
    BundleDetailLoaded {
        id: String,
        seq: u64,
        result: Box<Result<Option<ArtifactBundle>, String>>,
    },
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
                    let r2_needs_retry = Arc::new(AtomicBool::new(false));
                    let fleet_gen = Arc::new(AtomicU64::new(0));
                    let artifacts_seq = Arc::new(AtomicU64::new(0));
                    let telemetry_slots = Arc::new(Semaphore::new(3));
                    let image_decode_slots = Arc::new(Semaphore::new(4));

                    // Lightweight 1-second mtime watcher: ~0% CPU idle, instant sync when any AI Agent runs `stratos`!
                    {
                        let tx_watch = events_tx.clone();
                        let ctx_watch = ctx.clone();
                        let cmd_reload = watch_cmd_tx.clone();
                        let retry_flag = Arc::clone(&r2_needs_retry);
                        let watch_art_seq = Arc::clone(&artifacts_seq);
                        tokio::spawn(async move {
                            let ops_p = activity::ops_path().ok();
                            let ev_p = activity::events_path().ok();
                            let cfg_p = config::config_path().ok();
                            let art_p = artifacts::index_path().ok();
                            let focus_p = config::cache_dir().ok().map(|d| d.join("stratos-ui.focus"));

                            let mut last_ops_m = ops_p.as_deref().and_then(file_mtime);
                            let mut last_ev_m = ev_p.as_deref().and_then(file_mtime);
                            let mut last_cfg_m = cfg_p.as_deref().and_then(file_mtime);
                            let mut last_art_m = art_p.as_deref().and_then(file_mtime);
                            let mut last_focus_m = focus_p.as_deref().and_then(file_mtime);
                            let mut tick_count: u64 = 0;

                            // Initial immediate emission so secondary monitor populates on frame 1
                            let init_ops = activity::read_active_ops();
                            let init_ev = activity::read_recent_events(80);
                            let mut last_ev_id = init_ev.first().map(|e| e.id.clone());
                            let _ = tx_watch.send(WorkerEvent::AgentActivityUpdated {
                                active_ops: init_ops,
                                events: init_ev,
                            });
                            ctx_watch.request_repaint();
                            emit_artifacts_index(&watch_art_seq, &tx_watch, &ctx_watch).await;

                            let mut interval = tokio::time::interval(Duration::from_secs(1));
                            loop {
                                interval.tick().await;
                                tick_count += 1;

                                let cur_ops_m = ops_p.as_deref().and_then(file_mtime);
                                let cur_ev_m = ev_p.as_deref().and_then(file_mtime);
                                let cur_cfg_m = cfg_p.as_deref().and_then(file_mtime);
                                let cur_art_m = art_p.as_deref().and_then(file_mtime);
                                let cur_focus_m = focus_p.as_deref().and_then(file_mtime);

                                let activity_changed = cur_ops_m != last_ops_m || cur_ev_m != last_ev_m;
                                let config_changed = cur_cfg_m != last_cfg_m;
                                let artifacts_changed = cur_art_m != last_art_m;

                                if cur_focus_m.is_some() && cur_focus_m != last_focus_m {
                                    last_focus_m = cur_focus_m;
                                    let _ = tx_watch.send(WorkerEvent::FocusWindow);
                                    ctx_watch.request_repaint();
                                }

                                if artifacts_changed {
                                    last_art_m = cur_art_m;
                                    emit_artifacts_index(&watch_art_seq, &tx_watch, &ctx_watch).await;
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

                                    // When a new Agent event completes on a repo, auto-refresh that repo's live snapshot & R2!
                                    if newest_id != last_ev_id {
                                        last_ev_id = newest_id;
                                        if let Some(ev) = newest_ev {
                                            if let Some(path) = ev.project_path {
                                                let _ = cmd_reload.send(WorkerCmd::RefreshProject {
                                                    path,
                                                    with_remote: true,
                                                });
                                            }
                                            if matches!(
                                                ev.command.as_str(),
                                                "run" | "release" | "headless" | "r2"
                                            ) {
                                                let _ = cmd_reload
                                                    .send(WorkerCmd::RefreshR2 { force: false });
                                            }
                                        }
                                    }
                                }

                                if config_changed {
                                    last_cfg_m = cur_cfg_m;
                                    // An external Agent touched a new repo into config.json -> reload pool immediately!
                                    let _ = cmd_reload.send(WorkerCmd::RefreshFleet { with_remote: true });
                                } else if tick_count.is_multiple_of(30) {
                                    // Gentle 30-second heartbeat to prune stale ops & auto-retry R2 if boot/network failed
                                    let ops = activity::read_active_ops();
                                    let events = activity::read_recent_events(80);
                                    let _ = tx_watch.send(WorkerEvent::AgentActivityUpdated {
                                        active_ops: ops,
                                        events,
                                    });
                                    if retry_flag.load(Ordering::Relaxed)
                                        || tick_count.is_multiple_of(300)
                                    {
                                        let _ = cmd_reload
                                            .send(WorkerCmd::RefreshR2 { force: false });
                                    }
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
                                        engine.update_config(cfg.clone());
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
                                    Arc::clone(&fleet_gen),
                                    Arc::clone(&telemetry_slots),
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

                                // Concurrent R2 usage (respects 5-min TTL disk cache; falls back & auto-retries on transient error)
                                let e_r2 = engine.clone();
                                let tx3 = events_tx.clone();
                                let ctx3 = ctx.clone();
                                let retry3 = Arc::clone(&r2_needs_retry);
                                tokio::spawn(async move {
                                    let res = e_r2.r2_usage(false).await.map_err(|e| format!("{e:#}"));
                                    let needs_retry = match &res {
                                        Err(_) => true,
                                        Ok(report) => report.warning.is_some(),
                                    };
                                    retry3.store(needs_retry, Ordering::Relaxed);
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
                                engine.update_config(cfg.clone());
                                emit(WorkerEvent::ConfigUpdated(Box::new(cfg)));
                                spawn_fleet_hydration(
                                    engine.clone(),
                                    with_remote,
                                    Arc::clone(&fleet_gen),
                                    Arc::clone(&telemetry_slots),
                                    events_tx.clone(),
                                    ctx.clone(),
                                );
                            }
                            WorkerCmd::RefreshProject { path, with_remote } => {
                                let e = engine.clone();
                                let cur_gen = fleet_gen.load(Ordering::SeqCst);
                                let gen_ref = Arc::clone(&fleet_gen);
                                let tslots = Arc::clone(&telemetry_slots);
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::spawn(async move {
                                    let res = e
                                        .inspect_project(&path, with_remote)
                                        .await
                                        .map_err(|err| format!("{err:#}"));
                                    if let Ok(snap) = &res {
                                        if with_remote {
                                            spawn_latest_run_telemetry(
                                                &e,
                                                snap,
                                                Some((gen_ref, cur_gen)),
                                                tslots,
                                                &tx,
                                                &c,
                                            );
                                        }
                                    }
                                    let _ = tx.send(WorkerEvent::ProjectLoaded {
                                        path,
                                        result: Box::new(res),
                                        generation: cur_gen,
                                    });
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::RefreshR2 { force } => {
                                let e = engine.clone();
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                let retry = Arc::clone(&r2_needs_retry);
                                tokio::spawn(async move {
                                    let res = e.r2_usage(force).await.map_err(|err| format!("{err:#}"));
                                    let needs_retry = match &res {
                                        Err(_) => true,
                                        Ok(report) => report.warning.is_some(),
                                    };
                                    retry.store(needs_retry, Ordering::Relaxed);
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
                                    let outcome = pick_directory_native(title);
                                    let _ = tx.send(WorkerEvent::DirectoryPicked {
                                        scan,
                                        outcome,
                                    });
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::AddProject(path) => {
                                let mut cfg = config::load_config()
                                    .unwrap_or_else(|_| engine.config.clone());
                                match config::add_project(&mut cfg, &path, None) {
                                    Ok(added) => {
                                        if let Err(err) = config::save_config(&cfg) {
                                            emit(WorkerEvent::ErrorToast(format!("保存配置失败: {err:#}")));
                                            continue;
                                        }
                                        engine.update_config(cfg.clone());
                                        emit(WorkerEvent::PoolChanged {
                                            config: Box::new(cfg),
                                            message: if added {
                                                format!("已加入项目池：{}", path.display())
                                            } else {
                                                "该项目已在项目池中".to_owned()
                                            },
                                        });
                                        let e = engine.clone();
                                        let cur_gen = fleet_gen.load(Ordering::SeqCst);
                                        let gen_ref = Arc::clone(&fleet_gen);
                                        let tslots = Arc::clone(&telemetry_slots);
                                        let tx = events_tx.clone();
                                        let c = ctx.clone();
                                        tokio::spawn(async move {
                                            let res = e
                                                .inspect_project(&path, true)
                                                .await
                                                .map_err(|err| format!("{err:#}"));
                                            if let Ok(snap) = &res {
                                                spawn_latest_run_telemetry(
                                                    &e,
                                                    snap,
                                                    Some((gen_ref, cur_gen)),
                                                    tslots,
                                                    &tx,
                                                    &c,
                                                );
                                            }
                                            let _ = tx.send(WorkerEvent::ProjectLoaded {
                                                path,
                                                result: Box::new(res),
                                                generation: cur_gen,
                                            });
                                            c.request_repaint();
                                        });
                                    }
                                    Err(err) => {
                                        emit(WorkerEvent::ErrorToast(format!("添加项目失败: {err:#}")));
                                    }
                                }
                            }
                            WorkerCmd::ScanDirectory(root) => {
                                let scan_res = tokio::task::spawn_blocking({
                                    let r = root.clone();
                                    move || config::scan_directory(&r, 2)
                                })
                                .await;
                                match scan_res {
                                    Ok(Ok(found)) => {
                                        let mut cfg = config::load_config()
                                            .unwrap_or_else(|_| engine.config.clone());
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
                                        engine.update_config(cfg.clone());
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
                                            Arc::clone(&fleet_gen),
                                            Arc::clone(&telemetry_slots),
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
                                let mut cfg = config::load_config()
                                    .unwrap_or_else(|_| engine.config.clone());
                                if config::remove_project(&mut cfg, &path) {
                                    config::ignore_project(&mut cfg, &path);
                                    let _ = config::save_config(&cfg);
                                    engine.update_config(cfg.clone());
                                    emit(WorkerEvent::PoolChanged {
                                        config: Box::new(cfg),
                                        message: "已从项目池移除（后续自动扫描将忽略）".to_owned(),
                                    });
                                }
                            }
                            WorkerCmd::TogglePinProject(path) => {
                                let mut cfg =
                                    config::load_config().unwrap_or_else(|_| engine.config.clone());
                                if let Some(entry) =
                                    cfg.projects.iter_mut().find(|e| e.path == path)
                                {
                                    entry.pinned = !entry.pinned;
                                    if let Err(err) = config::save_config(&cfg) {
                                        emit(WorkerEvent::ErrorToast(format!(
                                            "保存置顶状态失败: {err:#}"
                                        )));
                                        continue;
                                    }
                                    engine.update_config(cfg.clone());
                                    emit(WorkerEvent::ConfigUpdated(Box::new(cfg)));
                                }
                            }
                            WorkerCmd::Onboard(req) => {
                                let e = engine.clone();
                                let cur_gen = fleet_gen.load(Ordering::SeqCst);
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
                                            let _ = tx.send(WorkerEvent::ProjectLoaded {
                                                path: dir,
                                                result: Box::new(Ok(snap)),
                                                generation: cur_gen,
                                            });
                                            c.request_repaint();
                                        }
                                    }
                                });
                            }
                            WorkerCmd::Dispatch { op_index, request } => {
                                let e = engine.clone();
                                let cur_gen = fleet_gen.load(Ordering::SeqCst);
                                let gen_ref = Arc::clone(&fleet_gen);
                                let tslots = Arc::clone(&telemetry_slots);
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
                                        spawn_latest_run_telemetry(
                                            &e,
                                            &snap,
                                            Some((gen_ref, cur_gen)),
                                            tslots,
                                            &tx,
                                            &c,
                                        );
                                        let _ = tx.send(WorkerEvent::ProjectLoaded {
                                            path: dir,
                                            result: Box::new(Ok(snap)),
                                            generation: cur_gen,
                                        });
                                        c.request_repaint();
                                    }
                                });
                            }
                            WorkerCmd::Headless { op_index, mut request } => {
                                let e = engine.clone();
                                let cur_gen = fleet_gen.load(Ordering::SeqCst);
                                let gen_ref = Arc::clone(&fleet_gen);
                                let art_seq = Arc::clone(&artifacts_seq);
                                let tslots = Arc::clone(&telemetry_slots);
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                let dir = request.dir.clone();
                                // Default auto-pull into canonical Stratos artifact vault once run_id is known
                                if request.pull_dir.is_none() {
                                    request.pull_to_vault = true;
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
                                    emit_artifacts_index(&art_seq, &tx, &c).await;
                                    if let Ok(snap) = e.inspect_project(&dir, true).await {
                                        spawn_latest_run_telemetry(
                                            &e,
                                            &snap,
                                            Some((gen_ref, cur_gen)),
                                            tslots,
                                            &tx,
                                            &c,
                                        );
                                        let _ = tx.send(WorkerEvent::ProjectLoaded {
                                            path: dir,
                                            result: Box::new(Ok(snap)),
                                            generation: cur_gen,
                                        });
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
                                    let _ = tx.send(WorkerEvent::RunDetailLoaded {
                                        run_id,
                                        result: Box::new(res),
                                    });
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::PullArtifacts {
                                dir,
                                run_id,
                                artifact,
                                force,
                            } => {
                                let e = engine.clone();
                                let art_seq = Arc::clone(&artifacts_seq);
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
                                            e.pull_artifacts_force(
                                                &dir,
                                                Some(id),
                                                artifact.as_deref(),
                                                &out_dir,
                                                force,
                                            )
                                            .await
                                            .map_err(|err| format!("{err:#}"))
                                        }
                                        Err(err) => Err(format!("{err:#}")),
                                    };
                                    let _ = tx.send(WorkerEvent::ArtifactsPulled {
                                        project_path: dir,
                                        result: Box::new(res),
                                    });
                                    emit_artifacts_index(&art_seq, &tx, &c).await;
                                });
                            }
                            WorkerCmd::RefreshArtifacts => {
                                let art_seq = Arc::clone(&artifacts_seq);
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::spawn(async move {
                                    emit_artifacts_index(&art_seq, &tx, &c).await;
                                });
                            }
                            WorkerCmd::LoadBundleDetail { id, seq } => {
                                let e = engine.clone();
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::task::spawn_blocking(move || {
                                    let res = e
                                        .load_artifact_bundle(&id)
                                        .map_err(|err| format!("{err:#}"));
                                    let _ = tx.send(WorkerEvent::BundleDetailLoaded {
                                        id,
                                        seq,
                                        result: Box::new(res),
                                    });
                                    c.request_repaint();
                                });
                            }
                            WorkerCmd::PruneArtifacts => {
                                let e = engine.clone();
                                let art_seq = Arc::clone(&artifacts_seq);
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::task::spawn_blocking(move || {
                                    match e.prune_artifact_bundles() {
                                        Ok(removed) => {
                                            let _ = tx.send(WorkerEvent::ArtifactsPruned(removed));
                                            let seq = art_seq.fetch_add(1, Ordering::SeqCst) + 1;
                                            match artifacts::try_list_bundles(None) {
                                                Ok(bundles) => {
                                                    let _ = tx.send(
                                                        WorkerEvent::ArtifactsIndexUpdated {
                                                            seq,
                                                            bundles,
                                                        },
                                                    );
                                                }
                                                Err(err) => {
                                                    let _ = tx.send(WorkerEvent::ErrorToast(
                                                        format!("读取产物索引失败：{err:#}"),
                                                    ));
                                                }
                                            }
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
                                let slots = Arc::clone(&image_decode_slots);
                                let tx = events_tx.clone();
                                let c = ctx.clone();
                                tokio::spawn(async move {
                                    let Ok(permit) = slots.acquire_owned().await else {
                                        return;
                                    };
                                    let decode_path = path.clone();
                                    let res = tokio::task::spawn_blocking(move || {
                                        let _held = permit;
                                        decode_image_file(&decode_path, thumb)
                                    })
                                    .await
                                    .unwrap_or_else(|e| Err(format!("解码任务异常: {e}")));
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
                                let mut cfg = config::load_config()
                                    .unwrap_or_else(|_| engine.config.clone());
                                cfg.hub_root = Some(path.canonicalize().unwrap_or(path));
                                if let Err(err) = config::save_config(&cfg) {
                                    emit(WorkerEvent::ErrorToast(format!("保存配置失败: {err:#}")));
                                    continue;
                                }
                                engine.update_config(cfg.clone());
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
                                let mut cfg = config::load_config()
                                    .unwrap_or_else(|_| engine.config.clone());
                                cfg.theme = Some(theme_str);
                                let _ = config::save_config(&cfg);
                                engine.update_config(cfg);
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

async fn emit_artifacts_index(
    seq_counter: &AtomicU64,
    tx: &Sender<WorkerEvent>,
    ctx: &egui::Context,
) {
    let seq = seq_counter.fetch_add(1, Ordering::SeqCst) + 1;
    let res = tokio::task::spawn_blocking(|| artifacts::try_list_bundles(None)).await;
    match res {
        Ok(Ok(bundles)) => {
            let _ = tx.send(WorkerEvent::ArtifactsIndexUpdated { seq, bundles });
        }
        Ok(Err(err)) => {
            let _ = tx.send(WorkerEvent::ErrorToast(format!(
                "读取产物索引失败：{err:#}"
            )));
        }
        Err(err) => {
            let _ = tx.send(WorkerEvent::ErrorToast(format!(
                "读取产物索引异常：{err}"
            )));
        }
    }
    ctx.request_repaint();
}

fn spawn_latest_run_telemetry(
    engine: &StratosEngine,
    snap: &ProjectSnapshot,
    expected_gen: Option<(Arc<AtomicU64>, u64)>,
    telemetry_slots: Arc<Semaphore>,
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
        if let Some((ref gen_ref, target)) = expected_gen {
            if gen_ref.load(Ordering::SeqCst) != target {
                return;
            }
        }
        let Ok(_permit) = telemetry_slots.acquire().await else {
            return;
        };
        if let Some((ref gen_ref, target)) = expected_gen {
            if gen_ref.load(Ordering::SeqCst) != target {
                return;
            }
        }
        if let Ok(detail) = e.fetch_run_telemetry(&slug, run_id).await {
            if let Some((ref gen_ref, target)) = expected_gen {
                if gen_ref.load(Ordering::SeqCst) != target {
                    return;
                }
            }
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
    fleet_gen: Arc<AtomicU64>,
    telemetry_slots: Arc<Semaphore>,
    tx: Sender<WorkerEvent>,
    ctx: egui::Context,
) {
    let my_gen = fleet_gen.fetch_add(1, Ordering::SeqCst) + 1;
    tokio::spawn(async move {
        let entries = engine.config.projects.clone();
        let mut local_tasks = tokio::task::JoinSet::new();
        for (order_idx, entry) in entries.into_iter().enumerate() {
            let e = engine.clone();
            local_tasks.spawn(async move {
                let mut snap = e.inspect_project_local(&entry.path).await.ok()?;
                if let Some(label) = entry.label {
                    snap.name = label;
                }
                Some((order_idx, snap))
            });
        }
        let mut indexed_locals = Vec::new();
        while let Some(res) = local_tasks.join_next().await {
            if let Ok(Some(pair)) = res {
                indexed_locals.push(pair);
            }
        }
        indexed_locals.sort_by_key(|(idx, _)| *idx);
        let local_snaps: Vec<ProjectSnapshot> =
            indexed_locals.into_iter().map(|(_, snap)| snap).collect();

        if fleet_gen.load(Ordering::SeqCst) != my_gen {
            return;
        }
        let _ = tx.send(WorkerEvent::FleetLoaded {
            snapshots: local_snaps.clone(),
            is_final: !with_remote,
            generation: my_gen,
        });
        ctx.request_repaint();

        if !with_remote {
            return;
        }

        let mut remote_tasks = tokio::task::JoinSet::new();
        for snap in local_snaps {
            let e = engine.clone();
            let gen_ref = Arc::clone(&fleet_gen);
            let tslots = Arc::clone(&telemetry_slots);
            let tx_p = tx.clone();
            let ctx_p = ctx.clone();
            remote_tasks.spawn(async move {
                if gen_ref.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                let hydrated = e.hydrate_project_remote(snap).await;
                if gen_ref.load(Ordering::SeqCst) != my_gen {
                    return;
                }
                spawn_latest_run_telemetry(
                    &e,
                    &hydrated,
                    Some((gen_ref, my_gen)),
                    tslots,
                    &tx_p,
                    &ctx_p,
                );
                let path = hydrated.path.clone();
                let _ = tx_p.send(WorkerEvent::ProjectLoaded {
                    path,
                    result: Box::new(Ok(hydrated)),
                    generation: my_gen,
                });
                ctx_p.request_repaint();
            });
        }
        while remote_tasks.join_next().await.is_some() {}
        if fleet_gen.load(Ordering::SeqCst) == my_gen {
            let _ = tx.send(WorkerEvent::FleetRemoteDone { generation: my_gen });
            ctx.request_repaint();
        }
    });
}

fn decode_image_file(path: &PathBuf, thumb: bool) -> Result<ColorImage, String> {
    let mut img = image::open(path).map_err(|e| format!("解码失败: {e}"))?;
    if thumb && (img.width() > 420 || img.height() > 260) {
        img = img.resize(420, 260, image::imageops::FilterType::Triangle);
    }
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

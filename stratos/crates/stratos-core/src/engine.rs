//! Coordinates local inspection, R2 telemetry, and explicit remote Actions operations.

use crate::{
    activity, artifacts, config, detect, github,
    model::{
        ArtifactBundle, ArtifactTextPreview, DispatchRequest, DispatchResult, Ecosystem,
        HeadlessRequest, HubHealth, OnboardRequest, OnboardResult, ProjectSnapshot, PullResult,
        R2UsageReport, RegisterBundleMeta, RunDetail, RunStatus, RunSummary, SecretState,
        SecretStatus, StratosConfig, WorkflowKind,
    },
    onboard,
    process::{capture, COMMAND_TIMEOUT, OUTPUT_LIMIT},
    r2,
    secrets::{
        inspect_env_health, load_env_file, redaction_values, sanitize_env, EnvValues, R2Credentials,
    },
};
use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use reqwest::Client;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use thiserror::Error;
use tokio::{
    process::Command,
    sync::{Mutex, Semaphore},
    task::JoinSet,
    time::sleep,
};

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("{0}")]
    InvalidUsage(String),
    #[error("No suitable hub workflow found. Run stratos onboard --dry-run or pass --workflow.")]
    NotOnboarded,
}

fn invalid(message: impl Into<String>) -> anyhow::Error {
    EngineError::InvalidUsage(message.into()).into()
}

/// Long-lived backend. Reuse an instance to share HTTP connections and bound pool refreshes.
#[derive(Clone)]
pub struct StratosEngine {
    pub config: StratosConfig,
    pub hub_root: Option<PathBuf>,
    client: Client,
    io_slots: Arc<Semaphore>,
    r2_refresh: Arc<Mutex<()>>,
    telemetry_cache_lock: Arc<Mutex<()>>,
    artifact_source: &'static str,
}

impl StratosEngine {
    pub fn new(config: StratosConfig) -> Result<Self> {
        let hub_root = config::discover_hub_root(&config);
        Ok(Self {
            config,
            hub_root,
            client: r2::client()?,
            io_slots: Arc::new(Semaphore::new(6)),
            r2_refresh: Arc::new(Mutex::new(())),
            telemetry_cache_lock: Arc::new(Mutex::new(())),
            artifact_source: "ui",
        })
    }

    pub fn load() -> Result<Self> {
        Self::new(config::load_config()?)
    }

    /// Label downloads initiated by the command-line client.
    pub fn with_cli_artifact_source(mut self) -> Self {
        self.artifact_source = "cli";
        self
    }

    fn env_path(&self) -> Option<PathBuf> {
        self.hub_root.as_ref().map(|root| root.join(".env.local"))
    }

    fn env_values(&self) -> Result<EnvValues> {
        match self.env_path().filter(|path| path.is_file()) {
            Some(path) => load_env_file(&path),
            None => Ok(EnvValues::new()),
        }
    }

    fn clean_error(error: anyhow::Error, values: &EnvValues) -> anyhow::Error {
        if error.is::<EngineError>() {
            error
        } else {
            anyhow!(sanitize_env(&format!("{error:#}"), values))
        }
    }

    /// Inspect without shelling out to GitHub or reading local credentials when offline.
    pub async fn inspect_project(&self, dir: &Path, with_remote: bool) -> Result<ProjectSnapshot> {
        let _permit = self.io_slots.acquire().await?;
        let dir = dir
            .canonicalize()
            .with_context(|| format!("Cannot open project directory: {}", dir.display()))?;
        if !dir.is_dir() {
            return Err(invalid("Expected a project directory"));
        }
        let root = detect::find_project_root(&dir);
        let local_dir = dir.clone();
        let local_root = root.clone();
        let local = tokio::task::spawn_blocking(move || {
            let build_root = detect::find_build_root(&local_dir, &local_root);
            let workflows = detect::detect_workflows(&local_root);
            (
                detect::detect_project_with_workflows(&build_root, &local_root, &workflows),
                workflows,
            )
        });
        let (git, local) = tokio::join!(detect::inspect_git(&root), local);
        let ((ecosystem, toolchain), workflows) = local?;
        let has_custom_pipeline = detect::has_custom_pipeline(&workflows);
        let has_headless = workflows
            .iter()
            .any(|workflow| workflow.kind == WorkflowKind::HubHeadless && workflow.uses_hub_v1);
        let is_onboarded = workflows.iter().any(|workflow| workflow.uses_hub_v1);
        let mut snapshot = ProjectSnapshot {
            name: root
                .file_name()
                .unwrap_or(root.as_os_str())
                .to_string_lossy()
                .into_owned(),
            path: root,
            ecosystem,
            toolchain,
            git,
            workflows,
            is_onboarded,
            has_headless,
            has_custom_pipeline,
            refreshed_at: Utc::now(),
            ..ProjectSnapshot::default()
        };
        if !is_onboarded && !has_custom_pipeline && ecosystem != Ecosystem::Unknown {
            snapshot
                .advice
                .push("Preview hub integration with stratos onboard --dry-run.".into());
        }
        if has_custom_pipeline && !is_onboarded {
            snapshot.advice.push(onboard::pipeline_advice(ecosystem));
        }
        if snapshot.git.remote_slug.is_none() {
            snapshot.secrets.note = "No GitHub origin; remote metadata is unavailable.".into();
        } else if !with_remote {
            snapshot.secrets = SecretStatus {
                state: SecretState::Unavailable,
                note: "Remote lookup is disabled.".into(),
                ..SecretStatus::default()
            };
        }
        if with_remote {
            let values = self.env_values().ok();
            let creds = values.as_ref().and_then(R2Credentials::from_env);
            let project_packs = self.project_packs(creds.as_ref(), &snapshot.toolchain);
            let remote = async {
                if let Some(slug) = &snapshot.git.remote_slug {
                    Some(tokio::join!(
                        github::fetch_repo_visibility(slug),
                        github::fetch_repo_secrets(slug),
                        github::list_runs(slug, 5)
                    ))
                } else {
                    None
                }
            };
            let (metadata, (warm, assets)) = tokio::join!(remote, project_packs);
            if let Some((visibility, secrets, runs)) = metadata {
                snapshot.visibility = visibility;
                snapshot.secrets = secrets;
                match runs {
                    Ok(runs) => snapshot.recent_runs = runs,
                    Err(_) => snapshot.advice.push("Recent GitHub runs are unavailable; check gh authentication and repository access.".into()),
                }
            }
            snapshot.toolchain.warmpack_in_r2 = warm;
            snapshot.toolchain.assets_in_r2 = assets;
            if warm == Some(false) && ecosystem == Ecosystem::MinecraftMod && is_onboarded {
                snapshot
                    .advice
                    .push("No matching warm pack in R2; consider stratos run --warm.".into());
            }
        }
        Ok(snapshot)
    }

    async fn project_packs(
        &self,
        creds: Option<&R2Credentials>,
        toolchain: &crate::model::ToolchainInfo,
    ) -> (Option<bool>, Option<bool>) {
        let Some(creds) = creds else {
            return (None, None);
        };
        tokio::join!(
            async {
                let fingerprint = toolchain.warmpack_fingerprint.as_ref()?;
                r2::head_with_client(
                    &self.client,
                    creds,
                    &format!("pack/warmpack-{fingerprint}.tar.zst"),
                )
                .await
                .ok()
            },
            async {
                let key = toolchain.assets_key.as_ref()?;
                r2::head_with_client(&self.client, creds, &format!("pack/assets-{key}.tar.zst"))
                    .await
                    .ok()
            }
        )
    }

    /// Refresh pool entries concurrently while retaining configuration order.
    pub async fn inspect_pool(&self, with_remote: bool) -> Vec<ProjectSnapshot> {
        let mut tasks = JoinSet::new();
        let engine = Arc::new(self.clone());
        for (index, entry) in self.config.projects.iter().cloned().enumerate() {
            let engine = Arc::clone(&engine);
            tasks.spawn(async move {
                let mut snapshot = engine
                    .inspect_project(&entry.path, with_remote)
                    .await
                    .unwrap_or_else(|error| ProjectSnapshot {
                        name: entry
                            .path
                            .file_name()
                            .unwrap_or(entry.path.as_os_str())
                            .to_string_lossy()
                            .into_owned(),
                        path: entry.path,
                        advice: vec![error.to_string()],
                        refreshed_at: Utc::now(),
                        ..ProjectSnapshot::default()
                    });
                if let Some(label) = entry.label {
                    snapshot.name = label;
                }
                (index, snapshot)
            });
        }
        let mut results = BTreeMap::new();
        while let Some(result) = tasks.join_next().await {
            if let Ok((index, snapshot)) = result {
                results.insert(index, snapshot);
            }
        }
        results.into_values().collect()
    }

    pub async fn r2_usage(&self, force_refresh: bool) -> Result<R2UsageReport> {
        let values = self.env_values()?;
        let Some(creds) = R2Credentials::from_env(&values) else {
            return Ok(R2UsageReport {
                warning: Some(
                    "Local R2 read credentials are unavailable; run stratos health for details."
                        .into(),
                ),
                ..R2UsageReport::default()
            });
        };
        let mut digest = Sha256::new();
        digest.update(creds.endpoint.expose());
        digest.update(b"\0");
        digest.update(creds.bucket.expose());
        let scope = hex::encode(digest.finalize());
        let path = config::cache_dir()?.join(format!("r2-{scope}.json"));
        let _refresh = self.r2_refresh.lock().await;
        r2::fetch_with_client(
            &self.client,
            &creds,
            &path,
            self.config.r2_cache_ttl_secs,
            force_refresh,
        )
        .await
        .map_err(|error| Self::clean_error(error, &values))
    }

    pub async fn onboard(&self, mut request: OnboardRequest) -> Result<OnboardResult> {
        let dir = request
            .dir
            .canonicalize()
            .context("Could not open onboarding directory")?;
        let root = detect::find_project_root(&dir);
        request.dir = root.clone();
        if let Some(preview) = onboard::preview_nested_pipeline(&request) {
            return Ok(preview);
        }
        if request.project_path.is_none() {
            let build = detect::find_build_root(&dir, &root);
            if build != root {
                request.project_path = build
                    .strip_prefix(&root)
                    .ok()
                    .and_then(|path| path.to_str())
                    .map(str::to_owned);
            }
        }
        if !onboard::validate_request(&request) {
            return Err(invalid(
                "Unsupported project, project path, or build options (Gradle and headless options require --kind mc)",
            ));
        }
        let hub = self
            .hub_root
            .as_ref()
            .context("Hub not found; run stratos config set-hub <path>")?;
        onboard::onboard_with_client(hub, request, Some(&self.client)).await
    }

    pub async fn dispatch_and_optionally_watch(
        &self,
        request: DispatchRequest,
        progress_cb: impl FnMut(&RunDetail),
    ) -> Result<DispatchResult> {
        self.dispatch(request, None, progress_cb).await
    }

    async fn dispatch(
        &self,
        request: DispatchRequest,
        artifact: Option<&str>,
        mut progress_cb: impl FnMut(&RunDetail),
    ) -> Result<DispatchResult> {
        if request.release && request.warm {
            return Err(invalid("--release and --warm are mutually exclusive"));
        }
        let snapshot = self.inspect_project(&request.dir, false).await?;
        let workflow = select_workflow(&snapshot, &request)?;
        let slug = snapshot
            .git
            .remote_slug
            .context("Project has no GitHub origin")?;
        let branch = request
            .ref_branch
            .or(snapshot.git.branch)
            .ok_or_else(|| invalid("Specify --ref when HEAD is detached"))?;
        if workflow.trim().is_empty()
            || workflow.starts_with('-')
            || branch.is_empty()
            || branch.starts_with('-')
        {
            return Err(invalid("Invalid workflow or branch name"));
        }
        let values = redaction_values(
            [snapshot.path.as_path()]
                .into_iter()
                .chain(self.hub_root.as_deref()),
        );
        let mut inputs = request.inputs;
        if request.release {
            if let Some((_, value)) = inputs.iter_mut().find(|(key, _)| key == "release") {
                *value = "true".into();
            } else {
                inputs.push(("release".into(), "true".into()));
            }
        }
        let keys: HashSet<_> = inputs.iter().map(|(key, _)| key).collect();
        if keys.len() != inputs.len() || keys.iter().any(|key| key.is_empty()) {
            return Err(invalid("Workflow input names must be nonempty and unique"));
        }
        let work = async {
            let mut result = DispatchResult { repo_slug: slug.clone(), workflow: workflow.clone(), ref_branch: branch.clone(), status: RunStatus::Queued, ..DispatchResult::default() };
            if request.push_first { push_branch(&snapshot.path, &branch).await?; }
            let (_, actor) = github::check_auth().await;
            let filters = ["--workflow", workflow.as_str(), "--branch", branch.as_str(), "--event", "workflow_dispatch"];
            let baseline = github::list_filtered_runs(&slug, 30, &filters).await;
            let dispatched_at = Utc::now();
            let direct_id = github::dispatch_workflow(&slug, &workflow, &branch, &inputs).await?;
            let discovered = if direct_id.is_none() {
                match baseline {
                    Ok(previous) => match find_dispatched(&slug, &filters, actor.as_deref(), previous, dispatched_at).await {
                        Ok(run) => run,
                        Err(error) => {
                            result.warnings.push(error.to_string());
                            None
                        }
                    },
                    Err(_) => {
                        result.warnings.push("Could not take a pre-dispatch run snapshot; not guessing which run to watch.".into());
                        None
                    }
                }
            } else { None };
            let run_id = direct_id.or_else(|| discovered.as_ref().map(|run| run.id));
            let Some(run_id) = run_id else {
                result.warnings.push("Workflow dispatched, but its run ID is unknown; check stratos status before retrying.".into());
                return Ok(result);
            };
            result.run_id = Some(run_id);
            result.run_url = Some(format!("https://github.com/{slug}/actions/runs/{run_id}"));
            if let Some(run) = discovered { result.status = run.status; result.duration_secs = run.duration_secs; }
            if request.watch || request.pull_dir.is_some() {
                let mut progress = RunDetail {
                    summary: RunSummary {
                        id: run_id,
                        workflow_name: workflow.clone(),
                        branch: branch.clone(),
                        status: result.status,
                        url: result.run_url.clone().unwrap_or_default(),
                        ..RunSummary::default()
                    },
                    ..RunDetail::default()
                };
                scrub_detail(&mut progress, &values);
                progress_cb(&progress);
                let final_detail = match github::watch_run(&slug, run_id, |detail| {
                    let mut detail = detail.clone();
                    scrub_detail(&mut detail, &values);
                    progress_cb(&detail);
                }).await {
                    Ok(detail) => {
                        result.status = detail.summary.status;
                        result.duration_secs = detail.summary.duration_secs;
                        detail
                    }
                    Err(error) => {
                        result.warnings.push(format!("Dispatch succeeded, but watching run {run_id} failed: {error:#}"));
                        result.status = RunStatus::Unknown;
                        return Ok(result);
                    }
                };
                result.cache_metric = github::run_cache_metric(&slug, run_id, &final_detail.jobs).await;
            }
            if let Some(out_dir) = &request.pull_dir {
                let meta = RegisterBundleMeta {
                    project_path: snapshot.path.clone(),
                    project_name: snapshot.name.clone(),
                    repo_slug: Some(slug.clone()),
                    workflow: Some(workflow.clone()),
                    branch: Some(branch.clone()),
                    run_id,
                    run_url: result.run_url.clone(),
                    root_dir: out_dir.clone(),
                    source: self.artifact_source.into(),
                };
                match self.pull_and_register(&slug, artifact, meta).await {
                    Ok(pulled) => attach_pull(&mut result, pulled),
                    Err(error) => result.warnings.push(format!("Artifact pull failed: {error:#}")),
                }
            }
            Ok(result)
        }.await;
        work.map(|mut result: DispatchResult| {
            for warning in &mut result.warnings {
                *warning = sanitize_env(warning, &values);
            }
            result
        })
        .map_err(|error| Self::clean_error(error, &values))
    }

    pub async fn headless_verify(
        &self,
        request: HeadlessRequest,
        progress_cb: impl FnMut(&RunDetail),
    ) -> Result<DispatchResult> {
        if request.scenarios.is_empty()
            || request.scenarios.iter().any(|scenario| {
                scenario.is_empty()
                    || matches!(scenario.as_str(), "." | "..")
                    || !scenario.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')
                    })
            })
        {
            return Err(invalid("Provide at least one valid headless scenario name"));
        }
        if request.props.iter().any(|prop| {
            prop.contains(['\r', '\n', '\0'])
                || !prop
                    .split_once('=')
                    .is_some_and(|(key, _)| !key.trim().is_empty())
        }) {
            return Err(invalid(
                "Headless properties must be key=value pairs, one per argument",
            ));
        }
        let workflows = detect::detect_workflows(&detect::find_project_root(&request.dir));
        let workflow = workflows
            .iter()
            .find(|workflow| workflow.kind == WorkflowKind::HubHeadless && workflow.uses_hub_v1)
            .ok_or(EngineError::NotOnboarded)?;
        let scenarios = request.scenarios;
        let mut inputs = vec![
            ("scenarios".into(), scenarios.join(",")),
            ("props".into(), request.props.join("\n")),
        ];
        if let Some(name) = &request.artifact_name {
            inputs.push(("artifact_name".into(), name.clone()));
        }
        let mut result = self
            .dispatch(
                DispatchRequest {
                    dir: request.dir,
                    workflow: Some(workflow.file_name.clone()),
                    ref_branch: request.ref_branch,
                    push_first: request.push_first,
                    watch: request.watch,
                    pull_dir: request.pull_dir,
                    inputs,
                    ..DispatchRequest::default()
                },
                request.artifact_name.as_deref(),
                progress_cb,
            )
            .await?;
        if let Some(pulled) = &mut result.pulled {
            let verified = pulled.headless_report.as_ref().is_some_and(|report| {
                report.overall_pass
                    && scenarios.iter().all(|name| {
                        report
                            .scenarios
                            .iter()
                            .any(|scenario| &scenario.name == name && scenario.passed)
                    })
            });
            if !verified {
                if let Some(report) = &mut pulled.headless_report {
                    report.overall_pass = false;
                }
                result.status = RunStatus::Failure;
                result
                    .warnings
                    .push("Downloaded artifact did not verify every requested scenario.".into());
            }
        }
        Ok(result)
    }

    pub async fn pull_artifacts(
        &self,
        dir: &Path,
        run_id: Option<u64>,
        artifact: Option<&str>,
        out_dir: &Path,
    ) -> Result<PullResult> {
        let project_path = artifact_project_root(dir)?;
        let slug = self.repo_slug(&project_path).await?;
        let values = redaction_values(
            [project_path.as_path(), out_dir]
                .into_iter()
                .chain(self.hub_root.as_deref()),
        );
        let pull = async {
            let (run_id, summary) = match run_id {
                Some(id) => (id, github::run_summary(&slug, id).await.ok()),
                None => {
                    let run = github::list_filtered_runs(&slug, 1, &["--status", "completed"])
                        .await?
                        .into_iter()
                        .next()
                        .context("No completed GitHub runs found")?;
                    (run.id, Some(run))
                }
            };
            let summary = summary.unwrap_or_default();
            let meta = RegisterBundleMeta {
                project_path,
                repo_slug: Some(slug.clone()),
                workflow: Some(summary.workflow_name).filter(|name| !name.is_empty()),
                branch: Some(summary.branch).filter(|branch| !branch.is_empty()),
                run_id,
                run_url: Some(format!("https://github.com/{slug}/actions/runs/{run_id}")),
                root_dir: out_dir.to_path_buf(),
                source: self.artifact_source.into(),
                ..RegisterBundleMeta::default()
            };
            self.pull_and_register(&slug, artifact, meta).await
        }
        .await;
        pull.map_err(|error| Self::clean_error(error, &values))
    }

    async fn pull_and_register(
        &self,
        slug: &str,
        artifact: Option<&str>,
        meta: RegisterBundleMeta,
    ) -> Result<PullResult> {
        github::download_artifacts_to(slug, meta.run_id, artifact, &meta.root_dir).await?;
        let hub = self.hub_root.clone();
        let bundle =
            tokio::task::spawn_blocking(move || artifacts::register_with_hub(meta, hub.as_deref()))
                .await?
                .context("Downloaded artifacts could not be indexed")?;
        let mut files: Vec<_> = bundle.files.into_iter().map(|file| file.path).collect();
        files.sort_unstable();
        Ok(PullResult {
            run_id: bundle.run_id,
            out_dir: bundle.root_dir,
            files,
            headless_report: bundle.headless_report,
            cache_metric: bundle.cache_metric,
        })
    }

    pub fn default_pull_dir(&self, dir: &Path, run_id: u64) -> Result<PathBuf> {
        artifacts::vault_run_dir(&artifact_project_root(dir)?, run_id)
    }

    pub fn list_artifact_bundles(&self, project_dir: Option<&Path>) -> Vec<ArtifactBundle> {
        let root = project_dir.map(|dir| {
            artifact_project_root(dir).unwrap_or_else(|_| detect::find_project_root(dir))
        });
        artifacts::list_bundles(root.as_deref())
    }

    pub fn register_artifact_dir(
        &self,
        project_dir: &Path,
        root_dir: &Path,
        run_id: Option<u64>,
        workflow: Option<String>,
        source: &str,
    ) -> Result<ArtifactBundle> {
        artifacts::register_with_hub(
            RegisterBundleMeta {
                project_path: artifact_project_root(project_dir)?,
                root_dir: root_dir.to_path_buf(),
                run_id: run_id.unwrap_or_default(),
                workflow,
                source: source.into(),
                ..RegisterBundleMeta::default()
            },
            self.hub_root.as_deref(),
        )
    }

    pub fn read_artifact_preview(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> Result<ArtifactTextPreview> {
        artifacts::read_preview_with_hub(path, max_bytes, self.hub_root.as_deref())
    }

    pub fn prune_artifact_bundles(&self) -> Result<usize> {
        artifacts::prune_missing_bundles()
    }

    pub async fn repo_slug(&self, dir: &Path) -> Result<String> {
        detect::inspect_git(dir)
            .await
            .remote_slug
            .context("Project has no GitHub origin")
    }

    pub async fn latest_run_id(&self, dir: &Path, completed: bool) -> Result<u64> {
        let slug = self.repo_slug(dir).await?;
        let values = self.env_values().unwrap_or_default();
        let filters: &[&str] = if completed {
            &["--status", "completed"]
        } else {
            &[]
        };
        github::list_filtered_runs(&slug, 1, filters)
            .await
            .map_err(|error| Self::clean_error(error, &values))?
            .first()
            .map(|run| run.id)
            .context("No matching GitHub runs found")
    }

    pub async fn fetch_run_detail(
        &self,
        slug: &str,
        run_id: u64,
        include_logs: bool,
    ) -> Result<RunDetail> {
        let values = self.env_values().unwrap_or_default();
        github::fetch_run_detail(slug, run_id, include_logs)
            .await
            .map(|mut detail| {
                scrub_detail(&mut detail, &values);
                detail
            })
            .map_err(|error| Self::clean_error(error, &values))
    }

    /// Fetch compact steps + artifact count + R2 cache hit metric for a run.
    /// Finished runs are cached locally in XDG cache (`run-telemetry.json`) for instant restarts.
    pub async fn fetch_run_telemetry(&self, slug: &str, run_id: u64) -> Result<RunDetail> {
        let cache_key = format!("{slug}#{run_id}");
        if let Ok(cache_path) = config::cache_dir().map(|d| d.join("run-telemetry.json")) {
            let _guard = self.telemetry_cache_lock.lock().await;
            if let Some(cached) = read_telemetry_cache(&cache_path, &cache_key) {
                return Ok(cached);
            }
        }
        let values = self.env_values().unwrap_or_default();
        let mut detail = github::fetch_run_telemetry(slug, run_id)
            .await
            .map_err(|error| Self::clean_error(error, &values))?;
        scrub_detail(&mut detail, &values);
        if detail.summary.status.is_finished() {
            if let Ok(cache_path) = config::cache_dir().map(|d| d.join("run-telemetry.json")) {
                let _guard = self.telemetry_cache_lock.lock().await;
                let _ = write_telemetry_cache(&cache_path, cache_key, &detail);
            }
        }
        Ok(detail)
    }

    pub async fn health_check(&self) -> HubHealth {
        let env = self
            .env_path()
            .map(|path| inspect_env_health(&path))
            .unwrap_or_default();
        let creds = self
            .env_values()
            .ok()
            .as_ref()
            .and_then(R2Credentials::from_env);
        let git = async {
            let mut command = Command::new("git");
            command.arg("--version");
            capture(command, "git --version", COMMAND_TIMEOUT, 1024, None)
                .await
                .is_ok_and(|output| output.status.success())
        };
        let gh = async {
            let installed = github::installed().await;
            let (authenticated, account) = if installed {
                github::check_auth().await
            } else {
                (false, None)
            };
            (installed, authenticated, account)
        };
        let reachable = async {
            Some(
                r2::head_with_client(&self.client, creds.as_ref()?, "pack/")
                    .await
                    .is_ok(),
            )
        };
        let (git_installed, (gh_installed, gh_authenticated, gh_account), r2_reachable) =
            tokio::join!(git, gh, reachable);
        HubHealth {
            hub_root: self.hub_root.clone(),
            hub_valid: self.hub_root.is_some(),
            env_file_present: env.present,
            env_file_mode_octal: env.mode_octal,
            env_keys_present: env.present_keys,
            env_keys_missing: env.missing_keys,
            gh_installed,
            gh_authenticated,
            gh_account,
            git_installed,
            r2_reachable,
        }
    }

    pub fn agent_snippet() -> &'static str {
        agent_snippet()
    }
}

pub fn agent_snippet() -> &'static str {
    "Inspect: stratos status --dir <repo> --json (use --offline for local-only).\nPreview integration: stratos onboard --dir <repo> --dry-run --json; reuse hub workflows in existing pipelines.\nBuild: stratos run --watch --json; use stratos release for Rust or stratos headless --scenarios <names> for Minecraft.\nCollect: stratos pull [--run-id <id>] --json (auto-indexed for stratos-ui), stratos artifacts list/show/read --json, or stratos logs --run-id <id> --json; stratos health diagnoses setup."
}

fn select_workflow(snapshot: &ProjectSnapshot, request: &DispatchRequest) -> Result<String> {
    if let Some(workflow) = &request.workflow {
        return Ok(workflow.clone());
    }
    let kind = if request.release {
        Some(WorkflowKind::HubRust)
    } else if request.warm {
        Some(WorkflowKind::HubWarm)
    } else {
        match snapshot.ecosystem {
            Ecosystem::MinecraftMod => Some(WorkflowKind::HubBuild),
            Ecosystem::Rust => Some(WorkflowKind::HubRust),
            Ecosystem::CppCmake | Ecosystem::CppMakefile => Some(WorkflowKind::HubCpp),
            _ => None,
        }
    };
    if let Some(workflow) = snapshot
        .workflows
        .iter()
        .find(|workflow| Some(workflow.kind) == kind && workflow.uses_hub_v1)
    {
        return Ok(workflow.file_name.clone());
    }
    if !request.release && !request.warm {
        let mut candidates = snapshot.workflows.iter().filter(|workflow| {
            workflow.uses_hub_v1
                && !matches!(
                    workflow.kind,
                    WorkflowKind::HubWarm | WorkflowKind::HubHeadless
                )
        });
        if let Some(workflow) = candidates.next() {
            if candidates.next().is_none() {
                return Ok(workflow.file_name.clone());
            }
            return Err(invalid(
                "Multiple hub workflows are available; specify --workflow",
            ));
        }
    }
    Err(EngineError::NotOnboarded.into())
}

async fn push_branch(dir: &Path, branch: &str) -> Result<()> {
    let reference = format!("refs/heads/{branch}");
    let mut check = Command::new("git");
    check
        .current_dir(dir)
        .args(["check-ref-format", &reference]);
    if !capture(check, "git check-ref-format", COMMAND_TIMEOUT, 1024, None)
        .await?
        .status
        .success()
    {
        return Err(invalid("Invalid branch name"));
    }
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .args(["push", "origin", &format!("{reference}:{reference}")])
        .env("GIT_TERMINAL_PROMPT", "0");
    capture(
        command,
        "git push",
        Duration::from_secs(120),
        OUTPUT_LIMIT,
        None,
    )
    .await?
    .checked("git push")?;
    Ok(())
}

async fn find_dispatched(
    slug: &str,
    filters: &[&str],
    actor: Option<&str>,
    previous: Vec<RunSummary>,
    dispatched_at: chrono::DateTime<Utc>,
) -> Result<Option<RunSummary>> {
    let known: HashSet<_> = previous.into_iter().map(|run| run.id).collect();
    for attempt in 0..6 {
        if attempt > 0 {
            sleep(Duration::from_secs(3)).await;
        }
        let runs = github::list_filtered_runs(slug, 30, filters).await?;
        let fresh = runs.into_iter().filter(|run| {
            run.id != 0
                && !known.contains(&run.id)
                && run
                    .created_at
                    .is_some_and(|date| date >= dispatched_at - chrono::Duration::seconds(2))
        });
        let mut candidate = None;
        for run in fresh {
            if let Some(actor) = actor {
                if !github::run_actor(slug, run.id)
                    .await?
                    .eq_ignore_ascii_case(actor)
                {
                    continue;
                }
            }
            if candidate.replace(run).is_some() {
                bail!("Several matching workflow dispatches appeared; not selecting one automatically.");
            }
        }
        if candidate.is_some() {
            return Ok(candidate);
        }
    }
    Ok(None)
}

fn scrub_detail(detail: &mut RunDetail, values: &EnvValues) {
    if values.is_empty() {
        return;
    }
    detail.summary.display_title = sanitize_env(&detail.summary.display_title, values);
    detail.summary.workflow_name = sanitize_env(&detail.summary.workflow_name, values);
    let logs = sanitize_env(&detail.log_lines.join("\n"), values);
    detail.log_lines = logs.lines().map(str::to_owned).collect();
    for job in &mut detail.jobs {
        job.name = sanitize_env(&job.name, values);
        for step in &mut job.steps {
            step.name = sanitize_env(&step.name, values);
        }
    }
    for artifact in &mut detail.artifacts {
        artifact.name = sanitize_env(&artifact.name, values);
    }
}

fn artifact_project_root(dir: &Path) -> Result<PathBuf> {
    let dir = dir
        .canonicalize()
        .context("Could not open the project directory")?;
    if !dir.is_dir() {
        return Err(invalid("Expected a project directory"));
    }
    Ok(activity::project_root(&dir).unwrap_or(dir))
}

fn attach_pull(result: &mut DispatchResult, pulled: PullResult) {
    if pulled
        .headless_report
        .as_ref()
        .is_some_and(|report| !report.overall_pass)
    {
        result.status = RunStatus::Failure;
    }
    if result.cache_metric.is_none() {
        result.cache_metric = pulled.cache_metric.clone();
    }
    result.pulled = Some(pulled);
}

fn read_telemetry_cache(path: &Path, key: &str) -> Option<RunDetail> {
    let raw = std::fs::read_to_string(path).ok()?;
    let map: BTreeMap<String, RunDetail> = serde_json::from_str(&raw).ok()?;
    map.get(key)
        .filter(|d| d.summary.status.is_finished())
        .cloned()
}

fn write_telemetry_cache(path: &Path, key: String, detail: &RunDetail) -> Result<()> {
    let mut map: BTreeMap<String, RunDetail> = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let mut compact = detail.clone();
    compact.log_lines.clear();
    map.insert(key, compact);
    while map.len() > 64 {
        let oldest = map
            .iter()
            .min_by_key(|(_, v)| v.summary.created_at)
            .map(|(k, _)| k.clone());
        match oldest {
            Some(k) => {
                map.remove(&k);
            }
            None => break,
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(&map)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::WorkflowFile;

    #[test]
    fn dispatch_uses_artifact_metrics_only_when_logs_have_no_metric() {
        let stats =
            github::parse_stats_json(r#"{"sccacheMode":"r2","cacheHits":45,"cacheMisses":0}"#);
        let mut result = DispatchResult::default();
        let pulled = PullResult {
            cache_metric: stats,
            ..PullResult::default()
        };
        attach_pull(&mut result, pulled.clone());
        assert_eq!(
            result.cache_metric.unwrap().summary_label,
            "R2 100.0% (45/45)"
        );
        result.cache_metric =
            github::parse_cache_metrics("使用本地磁盘 sccache\nCache hits 9\nCache misses 1");
        attach_pull(&mut result, pulled);
        assert_eq!(result.cache_metric.unwrap().summary_label, "Local 90.0%");
        assert!(result.pulled.unwrap().cache_metric.is_some());
    }

    #[test]
    fn selects_explicit_ecosystem_release_and_custom_workflows() -> Result<()> {
        let snapshot = ProjectSnapshot {
            ecosystem: Ecosystem::Rust,
            workflows: vec![
                WorkflowFile {
                    file_name: "hub-rust.yaml".into(),
                    kind: WorkflowKind::HubRust,
                    uses_hub_v1: true,
                    ..WorkflowFile::default()
                },
                WorkflowFile {
                    file_name: "pipeline.yml".into(),
                    kind: WorkflowKind::CustomMultiJob,
                    uses_hub_v1: true,
                    ..WorkflowFile::default()
                },
            ],
            ..ProjectSnapshot::default()
        };
        assert_eq!(
            select_workflow(&snapshot, &DispatchRequest::default())?,
            "hub-rust.yaml"
        );
        assert_eq!(
            select_workflow(
                &snapshot,
                &DispatchRequest {
                    release: true,
                    ..DispatchRequest::default()
                }
            )?,
            "hub-rust.yaml"
        );
        assert_eq!(
            select_workflow(
                &snapshot,
                &DispatchRequest {
                    workflow: Some("pipeline.yml".into()),
                    ..DispatchRequest::default()
                }
            )?,
            "pipeline.yml"
        );
        assert!(select_workflow(
            &snapshot,
            &DispatchRequest {
                warm: true,
                ..DispatchRequest::default()
            }
        )
        .unwrap_err()
        .is::<EngineError>());
        Ok(())
    }
}

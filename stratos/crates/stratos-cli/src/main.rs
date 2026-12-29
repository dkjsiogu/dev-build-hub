mod telemetry;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::Serialize;
use std::{
    env,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};
use stratos_core::{
    activity, config, detect,
    engine::{agent_snippet, EngineError, StratosEngine},
    model::{
        ArtifactBundle, DispatchRequest, DispatchResult, HeadlessRequest, OnboardRequest,
        ProjectSnapshot, PullResult, RunDetail, RunStatus,
    },
};

#[derive(Parser)]
#[command(
    version,
    about = "Inspect, build, and verify projects with dev-build-hub"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Launch the graphical client.
    Ui,
    /// Inspect the current project or every project in the pool.
    Status {
        #[command(flatten)]
        project: ProjectArgs,
        #[arg(long, conflicts_with = "dir")]
        all: bool,
        #[arg(long)]
        offline: bool,
    },
    /// Generate hub workflows, or preview without writing workflows.
    Onboard {
        #[command(flatten)]
        project: ProjectArgs,
        #[arg(long, value_enum)]
        kind: Option<Kind>,
        #[arg(long, num_args = 0..=1, value_name = "PREFIX")]
        with_headless: Option<Option<String>>,
        #[arg(long)]
        no_secrets: bool,
        #[arg(long)]
        commit: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        tasks: Option<String>,
        #[arg(long)]
        project_path: Option<String>,
        #[arg(long, value_name = "OWNER/REPO")]
        hub_repo: Option<String>,
    },
    /// Dispatch an existing hub workflow.
    Run {
        #[command(flatten)]
        remote: RemoteArgs,
        #[arg(long)]
        workflow: Option<String>,
        #[arg(long, conflicts_with = "warm")]
        release: bool,
        #[arg(long)]
        warm: bool,
        #[arg(long = "input", value_name = "KEY=VALUE", value_parser = parse_input)]
        inputs: Vec<(String, String)>,
    },
    /// Dispatch a fully optimized Rust release.
    Release {
        #[command(flatten)]
        remote: RemoteArgs,
    },
    /// Run Minecraft headless scenarios through the hub.
    Headless {
        #[command(flatten)]
        remote: RemoteArgs,
        #[arg(long, value_delimiter = ',', required = true, value_name = "SCENARIOS")]
        scenarios: Vec<String>,
        #[arg(long, value_name = "KEY=VALUE", num_args = 1..)]
        props: Vec<String>,
        #[arg(long)]
        artifact: Option<String>,
    },
    /// Download run artifacts and inspect any headless verdicts.
    Pull {
        #[command(flatten)]
        project: ProjectArgs,
        #[arg(long)]
        run_id: Option<u64>,
        #[arg(long)]
        artifact: Option<String>,
        #[arg(long)]
        out: Option<PathBuf>,
        /// Re-download and atomically replace even if already cached in the vault.
        #[arg(long)]
        force: bool,
    },
    /// Browse and maintain the local artifact index.
    Artifacts {
        #[command(subcommand)]
        command: ArtifactsAction,
    },
    /// Show run jobs, steps, artifacts, and the retained log tail.
    Logs {
        #[command(flatten)]
        project: ProjectArgs,
        #[arg(long)]
        run_id: Option<u64>,
        /// Maximum log lines to output (on failure, prioritizes failed step/error context).
        #[arg(long, default_value_t = 120, conflicts_with = "full")]
        tail: usize,
        /// Return all retained log lines without tail truncation.
        #[arg(long)]
        full: bool,
    },
    /// Show read-only R2 usage and warm-pack inventory.
    R2 {
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        json: bool,
    },
    /// Maintain the local project pool.
    Pool {
        #[command(subcommand)]
        command: PoolAction,
    },
    /// View configuration or set the local hub checkout.
    Config {
        #[command(subcommand)]
        command: ConfigAction,
    },
    /// Check the hub checkout, credential metadata, Git, and GitHub CLI.
    Health {
        #[arg(long)]
        json: bool,
    },
    /// Print four lines of usage guidance for automation agents.
    AgentSnippet,
}

#[derive(Subcommand)]
enum ArtifactsAction {
    /// List registered artifact bundles.
    List {
        #[command(flatten)]
        project: ProjectArgs,
        #[arg(long, conflicts_with = "dir")]
        all: bool,
        /// Include full file lists and headless check details from sidecar files.
        #[arg(long)]
        full: bool,
    },
    /// Show the files and metadata for a project's latest or selected run.
    Show {
        #[command(flatten)]
        project: ProjectArgs,
        #[arg(long)]
        run_id: Option<u64>,
    },
    /// Preview an artifact as bounded, redacted text.
    Read {
        path: PathBuf,
        #[arg(long, default_value_t = 65536)]
        max_bytes: usize,
        #[arg(long)]
        json: bool,
    },
    /// Index an existing artifact directory.
    Register {
        #[command(flatten)]
        project: ProjectArgs,
        #[arg(long)]
        path: PathBuf,
        #[arg(long)]
        run_id: Option<u64>,
        #[arg(long)]
        workflow: Option<String>,
    },
    /// Remove index entries whose directories are missing.
    Prune {
        #[arg(long)]
        json: bool,
    },
}

#[derive(ValueEnum, Clone, Copy)]
enum Kind {
    Mc,
    Rust,
    Cpp,
}

impl Kind {
    fn tag(self) -> &'static str {
        match self {
            Self::Mc => "mc",
            Self::Rust => "rust",
            Self::Cpp => "cpp",
        }
    }
}

#[derive(Args)]
struct ProjectArgs {
    #[arg(long, value_name = "PATH")]
    dir: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

impl ProjectArgs {
    fn dir(&self) -> &Path {
        self.dir.as_deref().unwrap_or(Path::new("."))
    }
}

#[derive(Args)]
struct RemoteArgs {
    #[command(flatten)]
    project: ProjectArgs,
    #[arg(long = "ref", value_name = "BRANCH")]
    ref_branch: Option<String>,
    #[arg(long)]
    push: bool,
    #[arg(long)]
    watch: bool,
    #[arg(long, num_args = 0..=1, value_name = "DIR")]
    pull: Option<Option<PathBuf>>,
}

impl RemoteArgs {
    fn pull_target(&self) -> (Option<PathBuf>, bool) {
        match &self.pull {
            None => (None, false),
            Some(None) => (None, true),
            Some(Some(dir)) => (Some(dir.clone()), false),
        }
    }

    fn dispatch_request(
        &self,
        workflow: Option<String>,
        release: bool,
        warm: bool,
        inputs: Vec<(String, String)>,
    ) -> DispatchRequest {
        let (pull_dir, pull_to_vault) = self.pull_target();
        DispatchRequest {
            dir: self.project.dir().into(),
            workflow,
            ref_branch: self.ref_branch.clone(),
            release,
            warm,
            push_first: self.push,
            inputs,
            watch: self.watch,
            pull_dir,
            pull_to_vault,
        }
    }

    fn progress<'a>(&self, activity: &'a mut telemetry::Invocation) -> impl FnMut(&RunDetail) + 'a {
        let json = self.project.json;
        let mut previous = String::new();
        move |detail| {
            activity.progress(detail);
            if json {
                return;
            }
            let mut message = format!("#{} {}", detail.summary.id, detail.summary.status);
            for job in &detail.jobs {
                let step = job
                    .steps
                    .iter()
                    .find(|step| step.status == RunStatus::InProgress);
                if let Some(step) = step {
                    message.push_str(&format!(" · {}: {}", job.name, step.name));
                } else {
                    message.push_str(&format!(" · {}: {}", job.name, job.status));
                }
            }
            if message != previous {
                eprintln!("{}", terminal_text(&message));
                previous = message;
            }
        }
    }

    fn result(&self, result: &DispatchResult) -> Result<u8> {
        if self.project.json {
            print_json(result)?;
        } else {
            println!(
                "{} · {} · {}",
                result.repo_slug, result.workflow, result.ref_branch
            );
            if let Some(url) = &result.run_url {
                println!("{} · {}", result.status, url);
            } else {
                println!("Dispatched (run ID not available)");
            }
            if let Some(seconds) = result.duration_secs {
                println!("Duration: {seconds}s");
            }
            if let Some(cache) = &result.cache_metric {
                println!("Cache: {}", cache.summary_label);
            }
            if let Some(pulled) = &result.pulled {
                print_pull(pulled);
            }
            for warning in &result.warnings {
                eprintln!("Warning: {}", terminal_text(warning));
            }
        }
        Ok(if result.status.is_failure() {
            3
        } else if (self.watch || self.pull.is_some())
            && (result.run_id.is_none() || result.status == RunStatus::Unknown)
            || self.pull.is_some() && result.pulled.is_none()
        {
            1
        } else {
            0
        })
    }
}

#[derive(Subcommand)]
enum PoolAction {
    List {
        #[arg(long)]
        json: bool,
    },
    Add {
        path: PathBuf,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Remove {
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    Scan {
        dir: PathBuf,
        #[arg(long, default_value_t = 3)]
        depth: usize,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ConfigAction {
    Show {
        #[arg(long)]
        json: bool,
    },
    SetHub {
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

fn parse_input(raw: &str) -> std::result::Result<(String, String), String> {
    let (key, value) = raw
        .split_once('=')
        .ok_or_else(|| "expected KEY=VALUE".to_owned())?;
    if key.is_empty() {
        return Err("expected a nonempty input key".into());
    }
    Ok((key.into(), value.into()))
}

fn print_json(value: &impl Serialize) -> Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, value)?;
    writeln!(stdout)?;
    Ok(())
}

fn terminal_text(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control() || matches!(character, '\t' | '\n'))
        .collect()
}

fn ui_binary() -> Option<PathBuf> {
    let file = format!("stratos-ui{}", env::consts::EXE_SUFFIX);
    let beside = env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join(&file)));
    let path = env::var_os("PATH").unwrap_or_default();
    beside
        .into_iter()
        .chain(env::split_paths(&path).map(|dir| dir.join(&file)))
        .find(|candidate| {
            let Ok(metadata) = candidate.metadata() else {
                return false;
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            metadata.is_file()
        })
}

fn launch_ui(path: &Path) -> Result<u8> {
    let status = Command::new(path)
        .status()
        .context("Could not launch stratos-ui")?;
    Ok(u8::from(!status.success()))
}

fn print_snapshot(snapshot: &ProjectSnapshot) {
    let integration = if snapshot.is_onboarded {
        "hub v1"
    } else {
        "not onboarded"
    };
    let branch = snapshot.git.branch.as_deref().unwrap_or("—");
    println!(
        "{}  ·  {}  ·  {integration}",
        terminal_text(&snapshot.name),
        snapshot.ecosystem
    );
    if !snapshot.toolchain.summary.is_empty() {
        println!("  {}", terminal_text(&snapshot.toolchain.summary));
    }
    if snapshot.git.is_git_repo {
        println!(
            "  {branch}  ·  {} changed  ·  ↑{} ↓{}",
            snapshot.git.dirty_files, snapshot.git.ahead, snapshot.git.behind
        );
    }
    if let Some(slug) = &snapshot.git.remote_slug {
        println!("  {slug}  ·  {:?}", snapshot.visibility);
    }
    if let Some(run) = snapshot.recent_runs.first() {
        println!(
            "  Latest: #{} {}  ·  {}",
            run.id,
            terminal_text(&run.workflow_name),
            run.status
        );
    }
    if !snapshot.secrets.note.is_empty() {
        println!("  {}", snapshot.secrets.note);
    }
    for advice in &snapshot.advice {
        println!("  {}", terminal_text(advice));
    }
}

fn print_pull(pull: &PullResult) {
    println!(
        "Run #{}: {} files → {}",
        pull.run_id,
        pull.files.len(),
        pull.out_dir.display()
    );
    if let Some(cache) = &pull.cache_metric {
        println!("Cache: {}", cache.summary_label);
    }
    if let Some(report) = &pull.headless_report {
        println!(
            "Headless: {}  ·  {} screenshots",
            if report.overall_pass { "PASS" } else { "FAIL" },
            report.all_screenshots.len()
        );
        for scenario in &report.scenarios {
            println!(
                "  {:4} {:<24} {}/{}",
                if scenario.passed { "PASS" } else { "FAIL" },
                terminal_text(&scenario.name),
                scenario.checks_passed,
                scenario.checks_total
            );
            for failed in &scenario.failed_checks {
                println!("       {}", terminal_text(failed));
            }
        }
    }
}

fn print_bundle(bundle: &ArtifactBundle) {
    println!("{} · {}", terminal_text(&bundle.project_name), bundle.id);
    println!(
        "Project: {}",
        terminal_text(&bundle.project_path.to_string_lossy())
    );
    println!(
        "Directory: {}",
        terminal_text(&bundle.root_dir.to_string_lossy())
    );
    println!(
        "Indexed: {} · {} · {} files · {} bytes{}",
        bundle.pulled_at,
        terminal_text(&bundle.source),
        bundle.total_files,
        bundle.total_bytes,
        if bundle.exists { "" } else { " · missing" },
    );
    for (label, value) in [
        ("Repository", &bundle.repo_slug),
        ("Workflow", &bundle.workflow),
        ("Branch", &bundle.branch),
    ] {
        if let Some(value) = value {
            println!("{label}: {}", terminal_text(value));
        }
    }
    if bundle.run_id > 0 {
        let url = bundle.run_url.as_deref().unwrap_or_default();
        println!("Run #{} {}", bundle.run_id, terminal_text(url));
    }
    if let Some(report) = &bundle.headless_report {
        println!(
            "Headless: {}",
            if report.overall_pass { "PASS" } else { "FAIL" }
        );
    }
    if let Some(metric) = &bundle.cache_metric {
        println!("Cache: {}", terminal_text(&metric.summary_label));
    }
    if !bundle.files.is_empty() {
        println!("\n{:<12} {:>12}  Path", "Kind", "Bytes");
        for file in &bundle.files {
            println!(
                "{:<12} {:>12}  {}",
                file.kind.to_string(),
                file.size_bytes,
                terminal_text(&file.rel_path)
            );
        }
    }
}

fn artifacts(
    engine: &StratosEngine,
    command: ArtifactsAction,
    invocation: &mut telemetry::Invocation,
) -> Result<()> {
    match command {
        ArtifactsAction::List { project, all, full } => {
            let filter = if all {
                None
            } else {
                project
                    .dir
                    .clone()
                    .or_else(|| activity::project_root(project.dir()))
            };
            let bundles = if full {
                engine.list_artifact_bundles_full(filter.as_deref())?
            } else {
                engine.try_list_artifact_bundles(filter.as_deref())?
            };
            if project.json {
                print_json(&bundles)?;
            } else if bundles.is_empty() {
                println!("No artifact bundles found.");
            } else {
                println!("{:<20} {:>12} {:>8}  Directory", "Project", "Run", "Files");
                for bundle in bundles {
                    println!(
                        "{:<20} {:>12} {:>8}  {}{}",
                        terminal_text(&bundle.project_name),
                        bundle.run_id,
                        bundle.total_files,
                        terminal_text(&bundle.root_dir.to_string_lossy()),
                        if bundle.exists { "" } else { " (missing)" },
                    );
                }
            }
        }
        ArtifactsAction::Show { project, run_id } => {
            let summary = engine
                .try_list_artifact_bundles(Some(project.dir()))?
                .into_iter()
                .find(|bundle| run_id.is_none_or(|id| bundle.run_id == id))
                .context("No matching artifact bundle found for this project")?;
            let bundle = engine
                .load_artifact_bundle(&summary.id)?
                .unwrap_or(summary);
            if project.json {
                print_json(&bundle)?;
            } else {
                print_bundle(&bundle);
            }
        }
        ArtifactsAction::Read {
            path,
            max_bytes,
            json,
        } => {
            let preview = engine.read_artifact_preview(&path, max_bytes)?;
            if json {
                print_json(&preview)?;
            } else {
                let content = terminal_text(&preview.content);
                print!("{content}");
                if !content.ends_with('\n') {
                    println!();
                }
                if preview.truncated {
                    eprintln!("Preview truncated ({} bytes in file).", preview.total_bytes);
                }
            }
        }
        ArtifactsAction::Register {
            project,
            path,
            run_id,
            workflow,
        } => {
            let bundle =
                engine.register_artifact_dir(project.dir(), &path, run_id, workflow, "register")?;
            invocation
                .update(|op| op.detail = format!("Indexed {} artifact files", bundle.total_files));
            if project.json {
                print_json(&bundle)?;
            } else {
                print_bundle(&bundle);
            }
        }
        ArtifactsAction::Prune { json } => {
            let removed = engine.prune_artifact_bundles()?;
            if json {
                print_json(&serde_json::json!({ "removed": removed }))?;
            } else {
                println!("Pruned {removed} missing artifact bundles.");
            }
        }
    }
    Ok(())
}

fn pool(action: PoolAction) -> Result<u8> {
    let mut settings = config::load_config()?;
    match action {
        PoolAction::List { json } => {
            if json {
                print_json(&settings.projects)?;
            } else if settings.projects.is_empty() {
                println!("Project pool is empty. Use stratos pool add <path> or stratos pool scan <dir>.");
            } else {
                for entry in settings.projects {
                    match entry.label {
                        Some(label) => {
                            println!("{}  ·  {}", terminal_text(&label), entry.path.display())
                        }
                        None => println!("{}", entry.path.display()),
                    }
                }
            }
        }
        PoolAction::Add { path, label, json } => {
            let added = config::add_project(&mut settings, &path, label)?;
            config::save_config(&settings)?;
            if json {
                print_json(&settings.projects)?;
            } else {
                println!(
                    "{} {}",
                    if added { "Added" } else { "Already tracked:" },
                    path.display()
                );
            }
        }
        PoolAction::Remove { path, json } => {
            let removed = config::remove_project(&mut settings, &path);
            if removed {
                config::save_config(&settings)?;
            }
            if json {
                print_json(&settings.projects)?;
            } else {
                println!(
                    "{} {}",
                    if removed { "Removed" } else { "Not tracked:" },
                    path.display()
                );
            }
        }
        PoolAction::Scan { dir, depth, json } => {
            let root = dir.canonicalize()?;
            let paths = config::scan_directory(&root, depth)?;
            if !settings.scan_roots.contains(&root) {
                settings.scan_roots.push(root);
            }
            let mut added = 0;
            for path in &paths {
                added += usize::from(config::add_project(&mut settings, path, None)?);
            }
            config::save_config(&settings)?;
            if json {
                print_json(&paths)?;
            } else {
                println!("Found {} projects; added {added} to the pool.", paths.len());
            }
        }
    }
    Ok(0)
}

fn configuration(action: ConfigAction) -> Result<u8> {
    let mut settings = config::load_config()?;
    match action {
        ConfigAction::Show { json } => {
            if json {
                print_json(&settings)?;
            } else {
                println!("Config: {}", config::config_path()?.display());
                println!(
                    "Hub: {}",
                    config::discover_hub_root(&settings)
                        .map_or_else(|| "not found".into(), |path| path.display().to_string())
                );
                println!(
                    "Pool: {} projects  ·  R2 TTL: {}s  ·  Theme: {}",
                    settings.projects.len(),
                    settings.r2_cache_ttl_secs,
                    settings.theme.as_deref().unwrap_or("system")
                );
            }
        }
        ConfigAction::SetHub { path, json } => {
            let path = path
                .canonicalize()
                .map_err(|_| EngineError::InvalidUsage("Hub path does not exist".into()))?;
            if !config::is_hub_root(&path) {
                return Err(EngineError::InvalidUsage(
                    "Path is not a dev-build-hub checkout".into(),
                )
                .into());
            }
            settings.hub_root = Some(path.clone());
            config::save_config(&settings)?;
            if json {
                print_json(&settings)?;
            } else {
                println!("Hub: {}", path.display());
            }
        }
    }
    Ok(0)
}

async fn run(action: Option<Action>) -> Result<u8> {
    let action = match action {
        Some(Action::Ui) => {
            return launch_ui(
                &ui_binary().context("stratos-ui not found beside stratos or on PATH")?,
            )
        }
        Some(Action::AgentSnippet) => {
            println!("{}", agent_snippet());
            return Ok(0);
        }
        Some(Action::Pool { command }) => return pool(command),
        Some(Action::Config { command }) => return configuration(command),
        Some(action) => action,
        None => {
            let has_display = ["DISPLAY", "WAYLAND_DISPLAY"]
                .iter()
                .any(|key| env::var_os(key).is_some_and(|value| !value.is_empty()));
            if has_display {
                if let Some(path) = ui_binary() {
                    return launch_ui(&path);
                }
            }
            let dir = env::current_dir()?;
            let root = detect::find_project_root(&dir);
            if config::is_project_dir(&root)
                || detect::ecosystem_at(&detect::find_build_root(&dir, &root))
                    != stratos_core::model::Ecosystem::Unknown
            {
                let snapshot = StratosEngine::load()?.inspect_project(&dir, false).await?;
                print_snapshot(&snapshot);
            } else {
                println!("stratos: status · onboard · run · release · headless · pull · artifacts · logs · r2 · pool · health\nRun stratos --help for options or stratos agent-snippet for a quick start.");
            }
            return Ok(0);
        }
    };
    let mut activity = telemetry::Invocation::start(&action);
    let result = tokio::select! {
        res = run_action(action, &mut activity) => res,
        _ = shutdown_signal() => {
            activity.cancel();
            return Ok(130);
        }
    };
    activity.finish(matches!(result, Ok(0)));
    result
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(sig) = term.as_mut() {
                    sig.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn run_action(action: Action, activity: &mut telemetry::Invocation) -> Result<u8> {
    let engine = StratosEngine::load()?.with_cli_artifact_source();
    match action {
        Action::Status {
            project,
            all,
            offline,
        } => {
            if all {
                let snapshots = engine.inspect_pool(!offline).await;
                activity.update(|op| op.detail = format!("检查了 {} 个项目", snapshots.len()));
                if project.json {
                    print_json(&snapshots)?;
                } else if snapshots.is_empty() {
                    println!("Project pool is empty. Use stratos pool add <path>.");
                } else {
                    for snapshot in &snapshots {
                        print_snapshot(snapshot);
                    }
                }
            } else {
                let snapshot = engine.inspect_project(project.dir(), !offline).await?;
                activity.update(|op| {
                    if let Some(run) = snapshot.recent_runs.first() {
                        telemetry::update_run(op, run);
                    }
                    op.project_name = snapshot.name.clone();
                    op.repo_slug = snapshot.git.remote_slug.clone();
                    op.branch = snapshot.git.branch.clone();
                    op.detail = format!(
                        "识别为 {} · {}",
                        snapshot.ecosystem,
                        if snapshot.is_onboarded {
                            "已接入"
                        } else {
                            "未接入"
                        }
                    );
                });
                if project.json {
                    print_json(&snapshot)?;
                } else {
                    print_snapshot(&snapshot);
                }
            }
        }
        Action::Onboard {
            project,
            kind,
            with_headless,
            no_secrets,
            commit,
            dry_run,
            tasks,
            project_path,
            hub_repo,
        } => {
            let result = engine
                .onboard(OnboardRequest {
                    dir: project.dir().into(),
                    kind: kind.map(|kind| kind.tag().into()),
                    with_headless: with_headless.is_some(),
                    headless_prefix: with_headless.flatten(),
                    no_secrets,
                    commit,
                    dry_run,
                    tasks,
                    project_path,
                    hub_repo,
                })
                .await?;
            activity.update(|op| {
                op.detail = if result.detected_kind == "multi-job" {
                    "已识别多 Job 流水线 · 未改动工作流".into()
                } else if !result.success {
                    String::new()
                } else if result.dry_run {
                    "已预览 onboard 变更".into()
                } else {
                    format!("已生成 {} 个工作流", result.planned_files.len())
                };
            });
            if project.json {
                print_json(&result)?;
            } else {
                println!("{}", terminal_text(&result.output));
                if let Some(advice) = result
                    .multi_job_advice
                    .as_ref()
                    .filter(|advice| !result.output.contains(advice.as_str()))
                {
                    println!("{advice}");
                }
                if let Some(hit) = result.warmpack_in_r2 {
                    println!(
                        "R2 warm pack: {}",
                        if hit { "available" } else { "not found" }
                    );
                }
            }
            return Ok(u8::from(!result.success));
        }
        Action::Run {
            remote,
            workflow,
            release,
            warm,
            inputs,
        } => {
            let result = engine
                .dispatch_and_optionally_watch(
                    remote.dispatch_request(workflow, release, warm, inputs),
                    remote.progress(activity),
                )
                .await?;
            activity.dispatch_result(&result);
            return remote.result(&result);
        }
        Action::Release { remote } => {
            let result = engine
                .dispatch_and_optionally_watch(
                    remote.dispatch_request(None, true, false, Vec::new()),
                    remote.progress(activity),
                )
                .await?;
            activity.dispatch_result(&result);
            return remote.result(&result);
        }
        Action::Headless {
            remote,
            scenarios,
            props,
            artifact,
        } => {
            let (pull_dir, pull_to_vault) = remote.pull_target();
            let request = HeadlessRequest {
                dir: remote.project.dir().into(),
                scenarios: scenarios
                    .into_iter()
                    .map(|name| name.trim().to_owned())
                    .collect(),
                props,
                ref_branch: remote.ref_branch.clone(),
                artifact_name: artifact,
                push_first: remote.push,
                watch: remote.watch,
                pull_dir,
                pull_to_vault,
            };
            let result = engine
                .headless_verify(request, remote.progress(activity))
                .await?;
            activity.dispatch_result(&result);
            return remote.result(&result);
        }
        Action::Pull {
            project,
            run_id,
            artifact,
            out,
            force,
        } => {
            let run_id = match run_id {
                Some(id) => id,
                None => {
                    let slug = engine.repo_slug(project.dir()).await?;
                    activity.update(|op| op.repo_slug = Some(slug.clone()));
                    engine.latest_run_id_for_slug(&slug, true).await?
                }
            };
            let out = match out {
                Some(out) => out,
                None => engine.default_pull_dir(project.dir(), run_id)?,
            };
            let result = engine
                .pull_artifacts_force(project.dir(), Some(run_id), artifact.as_deref(), &out, force)
                .await?;
            activity.update(|op| {
                op.run_id = Some(run_id);
                op.cache_summary = result
                    .cache_metric
                    .as_ref()
                    .map(|metric| metric.summary_label.clone());
                op.detail = format!("拉取 {} 个文件", result.files.len());
                if let Some(cache) = &op.cache_summary {
                    op.detail.push_str(&format!(" · {cache}"));
                }
            });
            if project.json {
                print_json(&result)?;
            } else {
                print_pull(&result);
            }
            if result
                .headless_report
                .is_some_and(|report| !report.overall_pass)
            {
                return Ok(3);
            }
        }
        Action::Artifacts { command } => artifacts(&engine, command, activity)?,
        Action::Logs {
            project,
            run_id,
            tail,
            full,
        } => {
            let slug = engine.repo_slug(project.dir()).await?;
            activity.update(|op| op.repo_slug = Some(slug.clone()));
            let id = match run_id {
                Some(id) => id,
                None => engine.latest_run_id_for_slug(&slug, true).await?,
            };
            let mut detail = engine.fetch_run_detail(&slug, id, true).await?;
            detail.apply_log_tail(tail, full);
            let total_lines = detail.log_total_lines.unwrap_or(detail.log_lines.len());
            activity.update(|op| {
                telemetry::update_run(op, &detail.summary);
                op.detail = if detail.log_truncated == Some(true) {
                    format!(
                        "读取运行 #{id} · {}/{} 行日志",
                        detail.log_lines.len(),
                        total_lines
                    )
                } else {
                    format!("读取运行 #{id} · {total_lines} 行日志")
                };
            });
            if project.json {
                print_json(&detail)?;
            } else {
                println!(
                    "Run #{id}  ·  {}  ·  {}",
                    terminal_text(&detail.summary.workflow_name),
                    detail.summary.status
                );
                if let Some(metric) = detail.extracted_cache {
                    println!("Cache: {}", metric.summary_label);
                }
                if detail.log_truncated == Some(true) {
                    println!(
                        "Showing {} of {} log lines (pass --full for all):",
                        detail.log_lines.len(),
                        total_lines
                    );
                }
                for line in detail.log_lines {
                    println!("{}", terminal_text(&line));
                }
            }
            if detail.summary.status.is_failure() {
                return Ok(3);
            }
        }
        Action::R2 { refresh, json } => {
            let report = engine.r2_usage(refresh).await?;
            activity.update(|op| {
                op.detail = if report.bucket_configured {
                    format!(
                        "读取 R2 用量 · {} 个对象 · {:.1}%",
                        report.total_objects, report.used_pct
                    )
                } else {
                    "R2 用量不可用".into()
                };
            });
            if json {
                print_json(&report)?;
            } else {
                if report.bucket_configured {
                    println!(
                        "R2: {:.2}/{:.2} GB  ·  {:.1}%  ·  {} objects{}",
                        report.total_bytes as f64 / 1e9,
                        report.quota_bytes as f64 / 1e9,
                        report.used_pct,
                        report.total_objects,
                        if report.from_cache { " (cached)" } else { "" }
                    );
                    for prefix in &report.prefixes {
                        println!(
                            "  {:<14} {:>9.2} MB  {:>8} objects  {:>5.1}% of used",
                            prefix.prefix,
                            prefix.bytes as f64 / 1e6,
                            prefix.objects,
                            prefix.pct_of_used
                        );
                    }
                    for pack in &report.packs {
                        println!("  {:>9.2} MB  {}", pack.bytes as f64 / 1e6, pack.key);
                    }
                }
                if let Some(warning) = report.warning {
                    println!("{warning}");
                }
            }
        }
        Action::Health { json } => {
            let health = engine.health_check().await;
            if json {
                print_json(&health)?;
            } else {
                println!(
                    "Hub   {}",
                    health
                        .hub_root
                        .map_or_else(|| "not found".into(), |path| path.display().to_string())
                );
                println!(
                    "Git   {}",
                    if health.git_installed {
                        "installed"
                    } else {
                        "missing"
                    }
                );
                println!(
                    "gh    {}",
                    if health.gh_authenticated {
                        health.gh_account.as_deref().unwrap_or("authenticated")
                    } else if health.gh_installed {
                        "not authenticated"
                    } else {
                        "missing"
                    }
                );
                println!(
                    "Env   {}",
                    if health.env_file_present {
                        health.env_file_mode_octal.as_deref().unwrap_or("present")
                    } else {
                        "not configured"
                    }
                );
                if !health.env_keys_missing.is_empty() {
                    println!("      Missing keys: {}", health.env_keys_missing.join(", "));
                }
                println!(
                    "R2    {}",
                    match health.r2_reachable {
                        Some(true) => "reachable",
                        Some(false) => "unreachable",
                        None => "not checked",
                    }
                );
            }
        }
        Action::Ui | Action::Pool { .. } | Action::Config { .. } | Action::AgentSnippet => {
            unreachable!()
        }
    }
    Ok(0)
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Cli::parse().command).await {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            let code = if error.is::<EngineError>() { 2 } else { 1 };
            eprintln!("Error: {}", terminal_text(&format!("{error:#}")));
            ExitCode::from(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valueless_and_valued_headless_options() {
        for (args, expected) in [
            (
                vec!["stratos", "onboard", "--with-headless", "--dry-run"],
                Some(None),
            ),
            (
                vec![
                    "stratos",
                    "onboard",
                    "--with-headless",
                    "sample",
                    "--dry-run",
                ],
                Some(Some("sample".into())),
            ),
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            assert!(
                matches!(cli.command, Some(Action::Onboard { with_headless, dry_run: true, .. }) if with_headless == expected)
            );
        }
    }

    #[test]
    fn parses_multiple_scenarios_properties_and_conflicts() {
        let cli = Cli::try_parse_from([
            "stratos",
            "headless",
            "--scenarios",
            "first,second",
            "--props",
            "render=high",
            "scene=wide",
            "--json",
        ])
        .unwrap();
        assert!(
            matches!(cli.command, Some(Action::Headless { scenarios, props, .. }) if scenarios == ["first", "second"] && props == ["render=high", "scene=wide"])
        );
        assert!(Cli::try_parse_from(["stratos", "run", "--warm", "--release"]).is_err());
        assert!(Cli::try_parse_from(["stratos", "status", "--all", "--dir", "."]).is_err());
        assert_eq!(
            parse_input("key=a=b").unwrap(),
            ("key".into(), "a=b".into())
        );
    }

    #[test]
    fn parses_valueless_and_valued_pull_and_force_and_full_flags() {
        let cli = Cli::try_parse_from(["stratos", "release", "--watch", "--pull"]).unwrap();
        if let Some(Action::Release { remote }) = cli.command {
            let (dir, vault) = remote.pull_target();
            assert_eq!(dir, None);
            assert!(vault);
        } else {
            panic!("expected Release");
        }
        let cli =
            Cli::try_parse_from(["stratos", "run", "--pull", "/tmp/out", "--watch"]).unwrap();
        if let Some(Action::Run { remote, .. }) = cli.command {
            let (dir, vault) = remote.pull_target();
            assert_eq!(dir, Some(PathBuf::from("/tmp/out")));
            assert!(!vault);
        } else {
            panic!("expected Run");
        }
        let cli = Cli::try_parse_from(["stratos", "pull", "--force"]).unwrap();
        assert!(matches!(cli.command, Some(Action::Pull { force: true, .. })));
        let cli = Cli::try_parse_from(["stratos", "artifacts", "list", "--all", "--full"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Action::Artifacts {
                command: ArtifactsAction::List {
                    all: true,
                    full: true,
                    ..
                }
            })
        ));
        let cli = Cli::try_parse_from([
            "stratos",
            "onboard",
            "--hub-repo",
            "my-org/my-hub",
            "--dry-run",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Some(Action::Onboard {
                hub_repo: Some(ref slug),
                dry_run: true,
                ..
            }) if slug == "my-org/my-hub"
        ));
    }
}

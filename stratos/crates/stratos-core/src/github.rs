//! Bounded, asynchronous GitHub CLI integration for Actions and repository metadata.

mod headless;
mod metrics;

pub use headless::inspect_headless_dir;
pub use metrics::{parse_cache_metrics, parse_stats_json};

use crate::{
    config,
    detect::valid_slug,
    model::{
        ArtifactInfo, CacheMetric, JobDetail, PullResult, RepoVisibility, RunDetail, RunStatus,
        RunStepInfo, RunSummary, SecretState, SecretStatus,
    },
    process::{capture, Captured, COMMAND_TIMEOUT, OUTPUT_LIMIT},
};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Datelike, Utc};
use regex::Regex;
use serde::{de::DeserializeOwned, Deserialize};
use std::{
    future::Future,
    io,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};
use tokio::{
    process::Command,
    time::{sleep, Instant},
};

const RUN_FIELDS: &str = "databaseId,workflowName,displayTitle,headBranch,event,status,conclusion,createdAt,updatedAt,url";
const DETAIL_FIELDS: &str = "databaseId,workflowName,displayTitle,headBranch,event,status,conclusion,createdAt,updatedAt,url,jobs,startedAt";
const LOG_LINES: usize = 20_000;

fn gh(args: &[&str]) -> Command {
    let mut command = Command::new("gh");
    command
        .args(args)
        .env("GH_HOST", "github.com")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_PAGER", "cat")
        .env("NO_COLOR", "1");
    command
}

async fn execute(args: &[&str], operation: &str) -> Result<Captured> {
    capture(gh(args), operation, COMMAND_TIMEOUT, OUTPUT_LIMIT, None)
        .await?
        .checked(operation)
}

async fn json<T: DeserializeOwned>(args: &[&str], operation: &str) -> Result<T> {
    let output = execute(args, operation).await?;
    serde_json::from_slice(&output.stdout)
        .with_context(|| format!("Invalid response from {operation}"))
}

fn check_slug(slug: &str) -> Result<()> {
    if !valid_slug(slug) {
        bail!("Expected a GitHub repository in owner/repo format");
    }
    Ok(())
}

pub async fn check_auth() -> (bool, Option<String>) {
    if let Ok(output) = execute(
        &["api", "--hostname", "github.com", "user", "--jq", ".login"],
        "gh auth check",
    )
    .await
    {
        let login = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !login.is_empty() && login != "null" {
            return (true, Some(login));
        }
    }
    (
        execute(
            &["auth", "status", "--hostname", "github.com"],
            "gh auth status",
        )
        .await
        .is_ok(),
        None,
    )
}

pub(crate) async fn installed() -> bool {
    execute(&["--version"], "gh --version").await.is_ok()
}

pub async fn fetch_repo_visibility(slug: &str) -> RepoVisibility {
    #[derive(Deserialize)]
    struct Response {
        visibility: String,
    }
    if check_slug(slug).is_err() {
        return RepoVisibility::Unknown;
    }
    match json::<Response>(
        &["repo", "view", slug, "--json", "visibility"],
        "gh repo view",
    )
    .await
    {
        Ok(response) if response.visibility == "PUBLIC" => RepoVisibility::Public,
        Ok(response) if matches!(response.visibility.as_str(), "PRIVATE" | "INTERNAL") => {
            RepoVisibility::Private
        }
        _ => RepoVisibility::Unknown,
    }
}

pub async fn fetch_repo_secrets(slug: &str) -> SecretStatus {
    #[derive(Deserialize)]
    struct Name {
        name: String,
    }
    let unavailable = || SecretStatus {
        state: SecretState::Unavailable,
        note:
            "Repository secret names are unavailable; organization secrets may still be inherited."
                .into(),
        ..SecretStatus::default()
    };
    if check_slug(slug).is_err() {
        return unavailable();
    }
    let Ok(names) = json::<Vec<Name>>(
        &["secret", "list", "--repo", slug, "--json", "name"],
        "gh secret list",
    )
    .await
    else {
        return unavailable();
    };
    let mut present_keys: Vec<_> = names
        .into_iter()
        .map(|entry| entry.name)
        .filter(|name| {
            name.bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
                && (name.starts_with("HUB_") || name.starts_with("MC_HUB_"))
        })
        .collect();
    present_keys.sort_unstable();
    present_keys.dedup();
    let complete = |prefix| {
        ["ENDPOINT", "BUCKET", "KEY_ID", "SECRET"]
            .iter()
            .all(|suffix| {
                present_keys
                    .binary_search(&format!("{prefix}{suffix}"))
                    .is_ok()
            })
    };
    let (state, note) = if complete("HUB_S3_") {
        (
            SecretState::ConfiguredHub,
            "Repository-level HUB_S3 credentials are configured.",
        )
    } else if complete("MC_HUB_S3_") {
        (
            SecretState::ConfiguredLegacyMc,
            "Repository-level legacy MC_HUB_S3 credentials are configured.",
        )
    } else {
        (SecretState::NotFoundRepoLevel, "No complete repository-level R2 secret set found. Organization secrets are not visible here; use secrets: inherit and check a run before assuming R2 is unavailable.")
    };
    SecretStatus {
        state,
        present_keys,
        note: note.into(),
    }
}

pub(crate) async fn set_secret(slug: &str, key: &str, value: &str) -> bool {
    if check_slug(slug).is_err() {
        return false;
    }
    capture(
        gh(&["secret", "set", key, "--repo", slug]),
        "gh secret set",
        COMMAND_TIMEOUT,
        1024,
        Some(value),
    )
    .await
    .is_ok_and(|output| output.status.success())
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ApiRun {
    database_id: u64,
    workflow_name: String,
    display_title: String,
    head_branch: String,
    event: String,
    status: String,
    conclusion: Option<String>,
    created_at: Option<DateTime<Utc>>,
    updated_at: Option<DateTime<Utc>>,
    started_at: Option<DateTime<Utc>>,
    url: String,
    jobs: Vec<ApiJob>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ApiJob {
    database_id: u64,
    name: String,
    status: String,
    conclusion: Option<String>,
    steps: Vec<ApiStep>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ApiStep {
    name: String,
    status: String,
    conclusion: Option<String>,
    number: u32,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
}

fn status(status: &str, conclusion: Option<&str>) -> RunStatus {
    match conclusion
        .filter(|value| !value.is_empty())
        .unwrap_or(status)
    {
        "queued" | "requested" | "pending" | "waiting" => RunStatus::Queued,
        "in_progress" => RunStatus::InProgress,
        "success" | "neutral" => RunStatus::Success,
        "failure" | "timed_out" | "action_required" | "startup_failure" | "stale" => {
            RunStatus::Failure
        }
        "cancelled" => RunStatus::Cancelled,
        "skipped" => RunStatus::Skipped,
        _ => RunStatus::Unknown,
    }
}

fn duration(start: Option<DateTime<Utc>>, end: Option<DateTime<Utc>>) -> Option<u64> {
    let (start, end) = (start?, end?);
    (start.year() > 1 && end.year() > 1).then_some(())?;
    (end - start).num_seconds().try_into().ok()
}

impl ApiRun {
    fn into_detail(self) -> RunDetail {
        let finished = self.status == "completed";
        let jobs = self
            .jobs
            .into_iter()
            .map(|job| JobDetail {
                id: job.database_id,
                name: job.name,
                status: status(&job.status, job.conclusion.as_deref()),
                steps: job
                    .steps
                    .into_iter()
                    .map(|step| RunStepInfo {
                        name: step.name,
                        status: status(&step.status, step.conclusion.as_deref()),
                        number: step.number,
                        duration_secs: duration(step.started_at, step.completed_at),
                    })
                    .collect(),
            })
            .collect();
        RunDetail {
            summary: RunSummary {
                id: self.database_id,
                workflow_name: self.workflow_name,
                display_title: self.display_title,
                branch: self.head_branch,
                event: self.event,
                status: status(&self.status, self.conclusion.as_deref()),
                created_at: self.created_at,
                updated_at: self.updated_at,
                duration_secs: finished
                    .then(|| {
                        duration(
                            self.started_at
                                .filter(|date| date.year() > 1)
                                .or(self.created_at),
                            self.updated_at,
                        )
                    })
                    .flatten(),
                url: self.url,
                cache_metric: None,
            },
            jobs,
            ..RunDetail::default()
        }
    }
}

pub async fn list_runs(slug: &str, limit: usize) -> Result<Vec<RunSummary>> {
    list_filtered_runs(slug, limit, &[]).await
}

pub(crate) async fn list_filtered_runs(
    slug: &str,
    limit: usize,
    filters: &[&str],
) -> Result<Vec<RunSummary>> {
    check_slug(slug)?;
    if limit == 0 {
        return Ok(Vec::new());
    }
    let count = limit.min(1000).to_string();
    let mut args = vec![
        "run", "list", "--repo", slug, "--limit", &count, "--json", RUN_FIELDS,
    ];
    args.extend_from_slice(filters);
    Ok(json::<Vec<ApiRun>>(&args, "gh run list")
        .await?
        .into_iter()
        .map(|run| run.into_detail().summary)
        .collect())
}

async fn view(slug: &str, run_id: u64) -> Result<ApiRun> {
    check_slug(slug)?;
    json(
        &[
            "run",
            "view",
            &run_id.to_string(),
            "--repo",
            slug,
            "--json",
            DETAIL_FIELDS,
        ],
        "gh run view",
    )
    .await
}

pub(crate) async fn run_summary(slug: &str, run_id: u64) -> Result<RunSummary> {
    Ok(view(slug, run_id).await?.into_detail().summary)
}

async fn artifacts(slug: &str, run_id: u64) -> Result<Vec<ArtifactInfo>> {
    #[derive(Deserialize)]
    struct Page {
        artifacts: Vec<ArtifactInfo>,
    }
    let endpoint = format!("repos/{slug}/actions/runs/{run_id}/artifacts?per_page=100");
    let output = execute(
        &["api", "--hostname", "github.com", &endpoint, "--paginate"],
        "gh run artifacts",
    )
    .await?;
    let mut artifacts = Vec::new();
    for page in serde_json::Deserializer::from_slice(&output.stdout).into_iter::<Page>() {
        artifacts.extend(page.context("Invalid run artifact metadata")?.artifacts);
    }
    Ok(artifacts)
}

pub(crate) async fn run_actor(slug: &str, run_id: u64) -> Result<String> {
    check_slug(slug)?;
    let endpoint = format!("repos/{slug}/actions/runs/{run_id}");
    let output = execute(
        &[
            "api",
            "--hostname",
            "github.com",
            &endpoint,
            "--jq",
            ".actor.login",
        ],
        "gh run actor",
    )
    .await?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

async fn logs(slug: &str, run_id: u64) -> Result<Vec<String>> {
    let id = run_id.to_string();
    capture_logs(
        gh(&["run", "view", &id, "--repo", slug, "--log"]),
        Duration::from_secs(90),
    )
    .await
}

async fn job_logs(slug: &str, job_id: u64) -> Result<Vec<String>> {
    let endpoint = format!("repos/{slug}/actions/jobs/{job_id}/logs");
    capture_logs(
        gh(&["api", "--hostname", "github.com", &endpoint]),
        COMMAND_TIMEOUT,
    )
    .await
}

async fn capture_logs(command: Command, timeout: Duration) -> Result<Vec<String>> {
    let output = capture(command, "gh run log", timeout, OUTPUT_LIMIT, None).await?;
    if !output.status.success() {
        return output.checked("gh run log").map(|_| Vec::new());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let text = if output.truncated {
        text.split_once('\n').map_or("", |(_, tail)| tail)
    } else {
        &text
    };
    Ok(log_lines(text))
}

fn log_lines(text: &str) -> Vec<String> {
    static BUCKET: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(sccache 已直连 R2[：:]\s*bucket=)\S+").unwrap());
    let mut lines: Vec<_> = text
        .trim_end()
        .lines()
        .rev()
        .take(LOG_LINES)
        .map(|line| BUCKET.replace_all(line, "${1}[REDACTED]").into_owned())
        .collect();
    lines.reverse();
    lines
}

async fn logs_with_job_fallback<Fut>(
    aggregate: Result<Vec<String>>,
    jobs: &[JobDetail],
    fetch_job: impl Fn(u64) -> Fut,
) -> Vec<String>
where
    Fut: Future<Output = Result<Vec<String>>>,
{
    if let Ok(lines) = aggregate {
        if !lines.is_empty() {
            return lines;
        }
    }
    let mut ids = jobs.iter().map(|job| job.id).filter(|id| *id != 0);
    let fetch_job = &fetch_job;
    let fetch = |id| async move {
        match id {
            Some(id) => fetch_job(id).await.unwrap_or_default(),
            None => Vec::new(),
        }
    };
    let (first, second, third) =
        tokio::join!(fetch(ids.next()), fetch(ids.next()), fetch(ids.next()));
    let mut lines = first;
    lines.extend(second);
    lines.extend(third);
    lines.drain(..lines.len().saturating_sub(LOG_LINES));
    lines
}

async fn log_artifact(
    slug: &str,
    run_id: u64,
    artifacts: &[ArtifactInfo],
) -> Option<(Vec<String>, Option<CacheMetric>)> {
    let artifact = artifacts
        .iter()
        .filter(|artifact| {
            !artifact.expired
                && (1..=metrics::MAX_LOG_ARTIFACT).contains(&artifact.size_bytes)
                && artifact.name.to_ascii_lowercase().contains("log")
        })
        .min_by_key(|artifact| (!artifact.name.ends_with("-log"), artifact.size_bytes))?;
    let dir = tempfile::tempdir().ok()?;
    download(
        slug,
        run_id,
        Some(&artifact.name),
        dir.path(),
        COMMAND_TIMEOUT,
    )
    .await
    .ok()?;
    tokio::task::spawn_blocking(move || {
        let files = headless::artifact_files(dir.path());
        let stats = metrics::artifact_stats(&files);
        let mut lines = Vec::new();
        for log in metrics::artifact_logs(&files) {
            lines.extend(log_lines(&log));
            lines.drain(..lines.len().saturating_sub(LOG_LINES));
        }
        (lines, stats)
    })
    .await
    .ok()
}

pub async fn fetch_run_detail(slug: &str, run_id: u64, include_logs: bool) -> Result<RunDetail> {
    check_slug(slug)?;
    let aggregate_logs = async {
        if include_logs {
            logs(slug, run_id).await
        } else {
            Ok(Vec::new())
        }
    };
    let (run, artifacts, aggregate) =
        tokio::try_join!(view(slug, run_id), artifacts(slug, run_id), async {
            Ok(aggregate_logs.await)
        })?;
    let mut detail = run.into_detail();
    if include_logs {
        let mut lines =
            logs_with_job_fallback(aggregate, &detail.jobs, |id| job_logs(slug, id)).await;
        let mut stats = None;
        if lines.is_empty() {
            if let Some((artifact_lines, artifact_stats)) =
                log_artifact(slug, run_id, &artifacts).await
            {
                lines = artifact_lines;
                stats = artifact_stats;
            }
        }
        detail.extracted_cache =
            stats.or_else(|| metrics::parse_lines(lines.iter().map(String::as_str)));
        detail.summary.cache_metric = detail.extracted_cache.clone();
        detail.log_lines = lines;
    }
    detail.artifacts = artifacts;
    Ok(detail)
}

/// Lightweight telemetry fetch for Overview / secondary-monitor rendering:
/// loads job steps + artifact metadata, and for finished runs inspects only tiny
/// `*-log` artifacts (<= 512 KiB) to recover exact `hub-*-stats.json` R2 hit rates
/// without downloading full run logs or large release archives.
pub async fn fetch_run_telemetry(slug: &str, run_id: u64) -> Result<RunDetail> {
    check_slug(slug)?;
    let (run, artifacts) = tokio::try_join!(view(slug, run_id), artifacts(slug, run_id))?;
    let mut detail = run.into_detail();
    if detail.summary.status.is_finished() {
        let small_logs: Vec<_> = artifacts
            .iter()
            .filter(|a| !a.expired && a.size_bytes > 0 && a.size_bytes <= 512 * 1024)
            .cloned()
            .collect();
        if let Some((lines, stats)) = log_artifact(slug, run_id, &small_logs).await {
            let metric = stats.or_else(|| metrics::parse_lines(lines.iter().map(String::as_str)));
            detail.extracted_cache = metric.clone();
            detail.summary.cache_metric = metric;
        }
    }
    detail.artifacts = artifacts;
    Ok(detail)
}

pub(crate) async fn run_cache_metric(
    slug: &str,
    run_id: u64,
    jobs: &[JobDetail],
) -> Option<CacheMetric> {
    let lines =
        logs_with_job_fallback(logs(slug, run_id).await, jobs, |id| job_logs(slug, id)).await;
    metrics::parse_lines(lines.iter().map(String::as_str))
}

/// Dispatch once. Some versions of gh return a run ID, others return no output.
pub async fn dispatch_workflow(
    slug: &str,
    workflow: &str,
    ref_branch: &str,
    inputs: &[(String, String)],
) -> Result<Option<u64>> {
    check_slug(slug)?;
    if workflow.trim().is_empty()
        || workflow.starts_with('-')
        || ref_branch.is_empty()
        || ref_branch.starts_with('-')
    {
        bail!("Invalid workflow or branch name");
    }
    let fields: std::collections::BTreeMap<_, _> =
        inputs.iter().map(|(key, value)| (key, value)).collect();
    if fields.len() != inputs.len() || fields.keys().any(|key| key.is_empty()) {
        bail!("Workflow input names must be nonempty and unique");
    }
    let mut args = vec![
        "workflow", "run", workflow, "--repo", slug, "--ref", ref_branch,
    ];
    let body = (!fields.is_empty())
        .then(|| serde_json::to_string(&fields))
        .transpose()?;
    if body.is_some() {
        args.push("--json");
    }
    let output = capture(
        gh(&args),
        "gh workflow run",
        COMMAND_TIMEOUT,
        OUTPUT_LIMIT,
        body.as_deref(),
    )
    .await?
    .checked("gh workflow run")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let prefix = format!(
        "https://github.com/{}/actions/runs/",
        slug.to_ascii_lowercase()
    );
    Ok(stdout.split_whitespace().find_map(|word| {
        let lower = word.to_ascii_lowercase();
        let tail = lower.strip_prefix(&prefix)?;
        tail.split(|character: char| !character.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    }))
}

/// Poll jobs and steps every three seconds. The callback also receives the final state.
pub async fn watch_run(
    slug: &str,
    run_id: u64,
    mut on_progress: impl FnMut(&RunDetail),
) -> Result<RunDetail> {
    let deadline = Instant::now() + Duration::from_secs(6 * 60 * 60);
    loop {
        let run = view(slug, run_id).await?;
        let completed = run.status == "completed";
        let detail = run.into_detail();
        on_progress(&detail);
        if completed {
            return Ok(detail);
        }
        if Instant::now() >= deadline {
            bail!("Timed out watching GitHub run {run_id}");
        }
        sleep(Duration::from_secs(3)).await;
    }
}

pub async fn download_artifacts(
    slug: &str,
    run_id: u64,
    artifact_name: Option<&str>,
    out_dir: &Path,
) -> Result<PullResult> {
    download_artifacts_to(slug, run_id, artifact_name, out_dir).await?;
    let out_dir = out_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let files = headless::artifact_files(&out_dir);
        let headless_report = headless::inspect_files(&out_dir, &files);
        let cache_metric = extract_downloaded_cache_metric(&files);
        PullResult {
            run_id,
            out_dir,
            files,
            headless_report,
            cache_metric,
        }
    })
    .await
    .context("Could not inspect downloaded artifacts")
}

pub(crate) async fn download_artifacts_to(
    slug: &str,
    run_id: u64,
    artifact_name: Option<&str>,
    out_dir: &Path,
) -> Result<()> {
    check_slug(slug)?;
    let out_dir = std::path::absolute(out_dir)?;
    match config::symlink_free_metadata(&out_dir) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("Could not inspect artifact output directory"),
    }
    tokio::fs::create_dir_all(&out_dir)
        .await
        .context("Could not create the artifact output directory")?;
    config::symlink_free_metadata(&out_dir)?;
    if tokio::fs::read_dir(&out_dir)
        .await?
        .next_entry()
        .await?
        .is_some()
    {
        bail!("Artifact output directory must be empty to avoid mixing runs");
    }
    let parent = out_dir
        .parent()
        .context("Expected an artifact output directory")?;
    let staging = tempfile::Builder::new()
        .prefix(".stratos-pull-")
        .tempdir_in(parent)?;
    download(
        slug,
        run_id,
        artifact_name,
        staging.path(),
        Duration::from_secs(600),
    )
    .await?;
    config::symlink_free_metadata(&out_dir)?;
    // On Unix rename replaces the empty destination and fails if another pull filled it.
    #[cfg(not(unix))]
    tokio::fs::remove_dir(&out_dir).await?;
    tokio::fs::rename(staging.path(), &out_dir)
        .await
        .context("Could not move downloaded artifacts into the output directory")
}

pub(crate) fn extract_downloaded_cache_metric(files: &[PathBuf]) -> Option<CacheMetric> {
    metrics::artifact_stats(files)
        .or_else(|| metrics::artifact_logs(files).find_map(|log| parse_cache_metrics(&log)))
}

async fn download(
    slug: &str,
    run_id: u64,
    artifact_name: Option<&str>,
    out_dir: &Path,
    timeout: Duration,
) -> Result<()> {
    let id = run_id.to_string();
    let mut command = gh(&["run", "download", &id, "--repo", slug]);
    command.arg("--dir").arg(out_dir);
    if let Some(artifact) = artifact_name {
        command.arg(format!("--name={artifact}"));
    }
    capture(command, "gh run download", timeout, OUTPUT_LIMIT, None)
        .await?
        .checked("gh run download")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_api_sizes_accept_rest_and_saved_json() -> Result<()> {
        for json in [
            r#"{"name":"build-log","size_in_bytes":12345}"#,
            r#"{"name":"build-log","size_bytes":12345}"#,
        ] {
            let artifact: ArtifactInfo = serde_json::from_str(json)?;
            assert_eq!(artifact.size_bytes, 12345);
            assert_eq!(serde_json::to_value(&artifact)?["size_bytes"], 12345);
        }
        let previous: PullResult = serde_json::from_str(r#"{"run_id":42}"#)?;
        assert!(previous.cache_metric.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn eof_or_empty_aggregate_logs_fall_back_to_at_most_three_jobs() {
        let jobs: Vec<_> = (1..=5)
            .map(|id| JobDetail {
                id,
                ..JobDetail::default()
            })
            .collect();
        for aggregate in [
            Err(anyhow::anyhow!("results-receiver: unexpected EOF")),
            Ok(log_lines(" \n \t\n")),
        ] {
            let lines = logs_with_job_fallback(aggregate, &jobs, |id| async move {
                match id {
                    1 => bail!("job log timed out"),
                    2 | 3 => Ok(vec![format!("job {id}")]),
                    _ => panic!("fetched too many logs"),
                }
            })
            .await;
            assert_eq!(lines, ["job 2", "job 3"]);
        }
        let aggregate = logs_with_job_fallback(Ok(vec!["aggregate".into()]), &jobs, |_| async {
            panic!("job log requested despite available aggregate logs");
        })
        .await;
        assert_eq!(aggregate, ["aggregate"]);
        let none = logs_with_job_fallback(Err(anyhow::anyhow!("timeout")), &jobs, |_| async {
            bail!("not available");
        })
        .await;
        assert!(none.is_empty());
    }

    #[test]
    fn artifact_files_prefer_structured_metrics_and_fall_back_to_hub_logs() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let nested = temp.path().join("build-log");
        std::fs::create_dir(&nested)?;
        std::fs::write(
            nested.join("hub-cpp.log"),
            "使用本地磁盘 sccache\nCache hits 9\nCache misses 1\n",
        )?;
        std::fs::write(
            nested.join("hub-cpp-stats.json"),
            r#"{"sccacheMode":"r2","cacheHits":45,"cacheMisses":0}"#,
        )?;
        std::fs::write(nested.join("hub-rust-stats.json"), "invalid")?;
        let files = headless::artifact_files(temp.path());
        assert_eq!(
            extract_downloaded_cache_metric(&files)
                .unwrap()
                .summary_label,
            "R2 100.0% (45/45)"
        );
        std::fs::remove_file(nested.join("hub-cpp-stats.json"))?;
        let files = headless::artifact_files(temp.path());
        assert_eq!(
            extract_downloaded_cache_metric(&files)
                .unwrap()
                .summary_label,
            "Local 90.0%"
        );
        Ok(())
    }

    #[test]
    fn maps_run_and_step_conclusions_and_durations() -> Result<()> {
        let response: ApiRun = serde_json::from_value(serde_json::json!({
            "databaseId": 42, "status": "completed", "conclusion": "timed_out", "createdAt": "2026-01-02T03:00:00Z",
            "startedAt": "2026-01-02T03:00:05Z", "updatedAt": "2026-01-02T03:00:10Z",
            "jobs": [{"databaseId": 7, "status": "completed", "conclusion": "failure", "steps": [
                {"number": 1, "status": "completed", "conclusion": "success", "startedAt": "2026-01-02T03:00:05Z", "completedAt": "2026-01-02T03:00:09Z"},
                {"number": 2, "status": "completed", "conclusion": "skipped", "startedAt": "0001-01-01T00:00:00Z", "completedAt": "0001-01-01T00:00:00Z"}
            ]}]
        }))?;
        let detail = response.into_detail();
        assert_eq!(detail.summary.status, RunStatus::Failure);
        assert_eq!(detail.summary.duration_secs, Some(5));
        assert_eq!(detail.jobs[0].steps[0].duration_secs, Some(4));
        assert_eq!(detail.jobs[0].steps[1].status, RunStatus::Skipped);
        assert_eq!(detail.jobs[0].steps[1].duration_secs, None);
        Ok(())
    }
}

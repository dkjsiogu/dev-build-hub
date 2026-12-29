//! Bounded, asynchronous GitHub REST (HTTP/2) integration with seamless `gh` CLI fallback.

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
    secrets::SecretValue,
};
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Datelike, Utc};
use regex::Regex;
use reqwest::{header, Client, StatusCode};
use serde::{de::DeserializeOwned, Deserialize};
use std::{
    env,
    future::Future,
    io,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};
use tokio::{
    process::Command,
    sync::{OnceCell, RwLock},
    time::{sleep, Instant},
};
use url::Url;

const DEFAULT_API_BASE: &str = "https://api.github.com";
const RUN_FIELDS: &str = "databaseId,workflowName,displayTitle,headBranch,event,status,conclusion,createdAt,updatedAt,url";
const DETAIL_FIELDS: &str = "databaseId,workflowName,displayTitle,headBranch,event,status,conclusion,createdAt,updatedAt,url,jobs,startedAt";
const LOG_LINES: usize = 20_000;

static GH_TOKEN_CACHE: LazyLock<RwLock<Option<SecretValue>>> = LazyLock::new(|| RwLock::new(None));
static FALLBACK_HTTP: OnceCell<Option<Client>> = OnceCell::const_new();

#[derive(Debug, Clone)]
pub(crate) struct RunWithActor {
    pub summary: RunSummary,
    pub actor: Option<String>,
}

fn force_cli_transport() -> bool {
    env::var_os("STRATOS_TEST_DIR").is_some_and(|v| !v.is_empty())
        || env::var("STRATOS_GH_TRANSPORT")
            .is_ok_and(|v| v.eq_ignore_ascii_case("cli"))
}

fn api_base() -> String {
    env::var("STRATOS_GITHUB_API_URL")
        .ok()
        .map(|s| s.trim_end_matches('/').to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_API_BASE.to_owned())
}

async fn resolve_token() -> Option<SecretValue> {
    if force_cli_transport() {
        return None;
    }
    if let Some(cached) = GH_TOKEN_CACHE.read().await.clone() {
        return Some(cached);
    }
    for var in ["GH_TOKEN", "GITHUB_TOKEN"] {
        if let Ok(value) = env::var(var) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                let secret = SecretValue::new(trimmed);
                *GH_TOKEN_CACHE.write().await = Some(secret.clone());
                return Some(secret);
            }
        }
    }
    let output = capture(
        gh(&["auth", "token", "--hostname", "github.com"]),
        "gh auth token",
        Duration::from_secs(10),
        4096,
        None,
    )
    .await
    .ok()?;
    if !output.status.success() || output.truncated {
        return None;
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if token.is_empty() {
        return None;
    }
    let secret = SecretValue::new(token);
    *GH_TOKEN_CACHE.write().await = Some(secret.clone());
    Some(secret)
}

async fn resolve_http_client(provided: Option<&Client>) -> Option<Client> {
    if let Some(client) = provided {
        return Some(client.clone());
    }
    FALLBACK_HTTP
        .get_or_init(|| async { crate::r2::client().ok() })
        .await
        .clone()
}

enum RestOutcome<T> {
    Ok(T),
    Forbidden,
    Fallback,
    Err(anyhow::Error),
}

async fn rest_get_response(
    client: &Client,
    token: &SecretValue,
    url: &Url,
) -> RestOutcome<reqwest::Response> {
    let Ok(mut auth) = header::HeaderValue::from_str(&format!("Bearer {}", token.expose())) else {
        return RestOutcome::Fallback;
    };
    auth.set_sensitive(true);
    let response = match client
        .get(url.clone())
        .header(header::AUTHORIZATION, auth)
        .header(header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header(header::USER_AGENT, "stratos-cli/0.1")
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(error) => {
            return RestOutcome::Err(anyhow::anyhow!(
                "GitHub API request failed: {}",
                if error.is_timeout() {
                    "timed out"
                } else {
                    "network error"
                }
            ));
        }
    };
    let status = response.status();
    if status.is_success() {
        return RestOutcome::Ok(response);
    }
    if status == StatusCode::UNAUTHORIZED {
        // Clear cached token so subsequent calls can re-read refreshed credentials.
        *GH_TOKEN_CACHE.write().await = None;
        return RestOutcome::Fallback;
    }
    if status == StatusCode::FORBIDDEN {
        let sso = response.headers().contains_key("x-github-sso");
        let rate_limited = response
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            == Some("0");
        return if sso || rate_limited {
            RestOutcome::Fallback
        } else {
            RestOutcome::Forbidden
        };
    }
    if status == StatusCode::NOT_FOUND || status.is_redirection() {
        return RestOutcome::Fallback;
    }
    RestOutcome::Err(anyhow::anyhow!("GitHub API returned HTTP {}", status.as_u16()))
}

async fn rest_get_json<T: DeserializeOwned>(
    client: &Client,
    token: &SecretValue,
    url: &Url,
) -> RestOutcome<(T, header::HeaderMap)> {
    match rest_get_response(client, token, url).await {
        RestOutcome::Ok(response) => {
            let headers = response.headers().clone();
            match response.json::<T>().await {
                Ok(parsed) => RestOutcome::Ok((parsed, headers)),
                Err(error) => RestOutcome::Err(anyhow::anyhow!("Invalid GitHub API JSON: {error}")),
            }
        }
        RestOutcome::Forbidden => RestOutcome::Forbidden,
        RestOutcome::Fallback => RestOutcome::Fallback,
        RestOutcome::Err(err) => RestOutcome::Err(err),
    }
}

fn parse_next_link(headers: &header::HeaderMap, origin_url: &Url) -> Option<Url> {
    let link = headers.get(header::LINK)?.to_str().ok()?;
    for part in link.split(',') {
        let mut segments = part.split(';');
        let raw_url = segments.next()?.trim();
        let is_next = segments.any(|seg| seg.trim().eq_ignore_ascii_case("rel=\"next\""));
        if !is_next {
            continue;
        }
        let trimmed = raw_url.strip_prefix('<')?.strip_suffix('>')?;
        let candidate = Url::parse(trimmed).ok()?;
        if candidate.scheme() == origin_url.scheme()
            && candidate.host_str() == origin_url.host_str()
            && candidate.port_or_known_default() == origin_url.port_or_known_default()
        {
            return Some(candidate);
        }
    }
    None
}

async fn rest_ctx(provided: Option<&Client>) -> Option<(Client, String, SecretValue)> {
    if force_cli_transport() {
        return None;
    }
    let token = resolve_token().await?;
    let client = resolve_http_client(provided).await?;
    Some((client, api_base(), token))
}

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
    check_auth_with_client(None).await
}

pub(crate) async fn check_auth_with_client(provided: Option<&Client>) -> (bool, Option<String>) {
    if let Some((client, base, token)) = rest_ctx(provided).await {
        if let Ok((authed, login)) = check_auth_rest(&client, &base, &token).await {
            return (authed, login);
        }
    }
    check_auth_cli().await
}

async fn check_auth_rest(
    client: &Client,
    base: &str,
    token: &SecretValue,
) -> std::result::Result<(bool, Option<String>), ()> {
    #[derive(Deserialize)]
    struct RestUser {
        login: String,
    }
    let url = Url::parse(&format!("{base}/user")).map_err(|_| ())?;
    match rest_get_json::<RestUser>(client, token, &url).await {
        RestOutcome::Ok((user, _)) => {
            let login = (!user.login.is_empty()).then_some(user.login);
            Ok((true, login))
        }
        RestOutcome::Forbidden | RestOutcome::Fallback | RestOutcome::Err(_) => Err(()),
    }
}

async fn check_auth_cli() -> (bool, Option<String>) {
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
    fetch_repo_visibility_with_client(None, slug).await
}

pub(crate) async fn fetch_repo_visibility_with_client(
    provided: Option<&Client>,
    slug: &str,
) -> RepoVisibility {
    if check_slug(slug).is_err() {
        return RepoVisibility::Unknown;
    }
    if let Some((client, base, token)) = rest_ctx(provided).await {
        if let Some(vis) = fetch_repo_visibility_rest(&client, &base, &token, slug).await {
            return vis;
        }
    }
    #[derive(Deserialize)]
    struct Response {
        visibility: String,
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

async fn fetch_repo_visibility_rest(
    client: &Client,
    base: &str,
    token: &SecretValue,
    slug: &str,
) -> Option<RepoVisibility> {
    #[derive(Deserialize)]
    struct RestRepo {
        #[serde(default)]
        visibility: Option<String>,
        #[serde(default)]
        private: bool,
    }
    let url = Url::parse(&format!("{base}/repos/{slug}")).ok()?;
    match rest_get_json::<RestRepo>(client, token, &url).await {
        RestOutcome::Ok((repo, _)) => match repo.visibility.as_deref() {
            Some("public") => Some(RepoVisibility::Public),
            Some("private" | "internal") => Some(RepoVisibility::Private),
            _ if repo.private => Some(RepoVisibility::Private),
            _ => Some(RepoVisibility::Public),
        },
        RestOutcome::Forbidden | RestOutcome::Fallback | RestOutcome::Err(_) => None,
    }
}

fn secret_status_from_names(names: Vec<String>) -> SecretStatus {
    let mut present_keys: Vec<_> = names
        .into_iter()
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

pub async fn fetch_repo_secrets(slug: &str) -> SecretStatus {
    fetch_repo_secrets_with_client(None, slug).await
}

pub(crate) async fn fetch_repo_secrets_with_client(
    provided: Option<&Client>,
    slug: &str,
) -> SecretStatus {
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
    if let Some((client, base, token)) = rest_ctx(provided).await {
        if let Some(status) = fetch_repo_secrets_rest(&client, &base, &token, slug).await {
            return status;
        }
    }
    let Ok(names) = json::<Vec<Name>>(
        &["secret", "list", "--repo", slug, "--json", "name"],
        "gh secret list",
    )
    .await
    else {
        return unavailable();
    };
    secret_status_from_names(names.into_iter().map(|e| e.name).collect())
}

async fn fetch_repo_secrets_rest(
    client: &Client,
    base: &str,
    token: &SecretValue,
    slug: &str,
) -> Option<SecretStatus> {
    #[derive(Deserialize)]
    struct RestSecret {
        name: String,
    }
    #[derive(Deserialize)]
    struct RestSecretsPage {
        secrets: Vec<RestSecret>,
    }
    let origin = Url::parse(&format!("{base}/repos/{slug}/actions/secrets?per_page=100")).ok()?;
    let mut names = Vec::new();
    let mut next_url = Some(origin.clone());
    while let Some(page_url) = next_url {
        match rest_get_json::<RestSecretsPage>(client, token, &page_url).await {
            RestOutcome::Ok((page, headers)) => {
                names.extend(page.secrets.into_iter().map(|s| s.name));
                next_url = parse_next_link(&headers, &origin);
            }
            RestOutcome::Forbidden => {
                // Plain 403 without SSO/rate-limit on a repo we don't administer:
                // gh CLI uses the same token, so avoid spawning a failing subprocess.
                return Some(SecretStatus {
                    state: SecretState::Unavailable,
                    note: "Repository secret names are unavailable; organization secrets may still be inherited.".into(),
                    ..SecretStatus::default()
                });
            }
            RestOutcome::Fallback | RestOutcome::Err(_) => return None,
        }
    }
    Some(secret_status_from_names(names))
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

#[derive(Default, Deserialize)]
#[serde(default)]
struct RestActor {
    login: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RestRun {
    id: u64,
    name: String,
    display_title: String,
    head_branch: String,
    event: String,
    status: String,
    conclusion: Option<String>,
    created_at: Option<DateTime<Utc>>,
    updated_at: Option<DateTime<Utc>>,
    run_started_at: Option<DateTime<Utc>>,
    html_url: String,
    actor: Option<RestActor>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RestJob {
    id: u64,
    name: String,
    status: String,
    conclusion: Option<String>,
    steps: Vec<RestStep>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RestStep {
    name: String,
    status: String,
    conclusion: Option<String>,
    number: u32,
    started_at: Option<DateTime<Utc>>,
    completed_at: Option<DateTime<Utc>>,
}

impl RestRun {
    fn into_summary(self) -> RunSummary {
        let finished = self.status == "completed";
        RunSummary {
            id: self.id,
            workflow_name: self.name,
            display_title: self.display_title,
            branch: self.head_branch,
            event: self.event,
            status: status(&self.status, self.conclusion.as_deref()),
            created_at: self.created_at,
            updated_at: self.updated_at,
            duration_secs: finished
                .then(|| {
                    duration(
                        self.run_started_at
                            .filter(|date| date.year() > 1)
                            .or(self.created_at),
                        self.updated_at,
                    )
                })
                .flatten(),
            url: self.html_url,
            cache_metric: None,
        }
    }

    fn into_with_actor(self) -> RunWithActor {
        let actor = self
            .actor
            .as_ref()
            .map(|a| a.login.clone())
            .filter(|login| !login.is_empty());
        RunWithActor {
            summary: self.into_summary(),
            actor,
        }
    }
}

impl RestJob {
    fn into_detail(self) -> JobDetail {
        JobDetail {
            id: self.id,
            name: self.name,
            status: status(&self.status, self.conclusion.as_deref()),
            steps: self
                .steps
                .into_iter()
                .map(|step| RunStepInfo {
                    name: step.name,
                    status: status(&step.status, step.conclusion.as_deref()),
                    number: step.number,
                    duration_secs: duration(step.started_at, step.completed_at),
                })
                .collect(),
        }
    }
}

pub async fn list_runs(slug: &str, limit: usize) -> Result<Vec<RunSummary>> {
    list_filtered_runs(slug, limit, &[]).await
}

pub(crate) async fn list_runs_with_client(
    client: Option<&Client>,
    slug: &str,
    limit: usize,
) -> Result<Vec<RunSummary>> {
    list_filtered_runs_with_client(client, slug, limit, &[]).await
}

pub(crate) async fn list_filtered_runs(
    slug: &str,
    limit: usize,
    filters: &[&str],
) -> Result<Vec<RunSummary>> {
    list_filtered_runs_with_client(None, slug, limit, filters).await
}

pub(crate) async fn list_filtered_runs_with_client(
    provided: Option<&Client>,
    slug: &str,
    limit: usize,
    filters: &[&str],
) -> Result<Vec<RunSummary>> {
    Ok(list_filtered_runs_with_actor(provided, slug, limit, filters)
        .await?
        .into_iter()
        .map(|run| run.summary)
        .collect())
}

pub(crate) async fn list_filtered_runs_with_actor(
    provided: Option<&Client>,
    slug: &str,
    limit: usize,
    filters: &[&str],
) -> Result<Vec<RunWithActor>> {
    check_slug(slug)?;
    if limit == 0 {
        return Ok(Vec::new());
    }
    if let Some((client, base, token)) = rest_ctx(provided).await {
        match list_runs_rest(&client, &base, &token, slug, limit, filters).await {
            RestOutcome::Ok(runs) => return Ok(runs),
            RestOutcome::Forbidden | RestOutcome::Fallback => {}
            RestOutcome::Err(err) => return Err(err),
        }
    }
    let count = limit.min(1000).to_string();
    let mut args = vec![
        "run", "list", "--repo", slug, "--limit", &count, "--json", RUN_FIELDS,
    ];
    args.extend_from_slice(filters);
    Ok(json::<Vec<ApiRun>>(&args, "gh run list")
        .await?
        .into_iter()
        .map(|run| RunWithActor {
            summary: run.into_detail().summary,
            actor: None,
        })
        .collect())
}

async fn list_runs_rest(
    client: &Client,
    base: &str,
    token: &SecretValue,
    slug: &str,
    limit: usize,
    filters: &[&str],
) -> RestOutcome<Vec<RunWithActor>> {
    #[derive(Deserialize)]
    struct RestRunsPage {
        workflow_runs: Vec<RestRun>,
    }
    let mut workflow = None;
    let mut query: Vec<(&str, String)> = vec![("per_page", limit.clamp(1, 100).to_string())];
    let mut idx = 0;
    while idx < filters.len() {
        let Some(val) = filters.get(idx + 1) else {
            return RestOutcome::Fallback;
        };
        match filters[idx] {
            "--workflow" => workflow = Some(*val),
            "--branch" => query.push(("branch", (*val).to_owned())),
            "--event" => query.push(("event", (*val).to_owned())),
            "--status" => query.push(("status", (*val).to_owned())),
            _ => return RestOutcome::Fallback,
        }
        idx += 2;
    }
    let mut url = match Url::parse(base) {
        Ok(u) => u,
        Err(_) => return RestOutcome::Fallback,
    };
    {
        let Ok(mut segs) = url.path_segments_mut() else {
            return RestOutcome::Fallback;
        };
        let (owner, repo) = slug.split_once('/').unwrap();
        segs.push("repos").push(owner).push(repo).push("actions");
        if let Some(wf) = workflow {
            segs.push("workflows").push(wf);
        }
        segs.push("runs");
    }
    {
        let mut qp = url.query_pairs_mut();
        for (k, v) in &query {
            qp.append_pair(k, v);
        }
    }
    let origin = url.clone();
    let mut runs = Vec::new();
    let mut next_url = Some(url);
    while let Some(page_url) = next_url {
        match rest_get_json::<RestRunsPage>(client, token, &page_url).await {
            RestOutcome::Ok((page, headers)) => {
                runs.extend(page.workflow_runs.into_iter().map(RestRun::into_with_actor));
                if runs.len() >= limit {
                    runs.truncate(limit);
                    break;
                }
                next_url = parse_next_link(&headers, &origin);
            }
            RestOutcome::Forbidden | RestOutcome::Fallback => return RestOutcome::Fallback,
            RestOutcome::Err(err) => return RestOutcome::Err(err),
        }
    }
    RestOutcome::Ok(runs)
}

async fn view_summary_rest(
    client: &Client,
    base: &str,
    token: &SecretValue,
    slug: &str,
    run_id: u64,
) -> RestOutcome<RunSummary> {
    let url = match Url::parse(&format!("{base}/repos/{slug}/actions/runs/{run_id}")) {
        Ok(u) => u,
        Err(_) => return RestOutcome::Fallback,
    };
    match rest_get_json::<RestRun>(client, token, &url).await {
        RestOutcome::Ok((run, _)) => RestOutcome::Ok(run.into_summary()),
        RestOutcome::Forbidden | RestOutcome::Fallback => RestOutcome::Fallback,
        RestOutcome::Err(err) => RestOutcome::Err(err),
    }
}

async fn view_jobs_rest(
    client: &Client,
    base: &str,
    token: &SecretValue,
    slug: &str,
    run_id: u64,
) -> RestOutcome<Vec<JobDetail>> {
    #[derive(Deserialize)]
    struct RestJobsPage {
        jobs: Vec<RestJob>,
    }
    let origin = match Url::parse(&format!(
        "{base}/repos/{slug}/actions/runs/{run_id}/jobs?per_page=100"
    )) {
        Ok(u) => u,
        Err(_) => return RestOutcome::Fallback,
    };
    let mut jobs = Vec::new();
    let mut next_url = Some(origin.clone());
    while let Some(page_url) = next_url {
        match rest_get_json::<RestJobsPage>(client, token, &page_url).await {
            RestOutcome::Ok((page, headers)) => {
                jobs.extend(page.jobs.into_iter().map(RestJob::into_detail));
                next_url = parse_next_link(&headers, &origin);
            }
            RestOutcome::Forbidden | RestOutcome::Fallback => return RestOutcome::Fallback,
            RestOutcome::Err(err) => return RestOutcome::Err(err),
        }
    }
    RestOutcome::Ok(jobs)
}

async fn view_with_jobs_with_client(
    provided: Option<&Client>,
    slug: &str,
    run_id: u64,
) -> Result<RunDetail> {
    check_slug(slug)?;
    if let Some((client, base, token)) = rest_ctx(provided).await {
        let (summary_res, jobs_res) = tokio::join!(
            view_summary_rest(&client, &base, &token, slug, run_id),
            view_jobs_rest(&client, &base, &token, slug, run_id),
        );
        match (summary_res, jobs_res) {
            (RestOutcome::Ok(summary), RestOutcome::Ok(jobs)) => {
                return Ok(RunDetail {
                    summary,
                    jobs,
                    ..RunDetail::default()
                });
            }
            (RestOutcome::Forbidden | RestOutcome::Fallback, _)
            | (_, RestOutcome::Forbidden | RestOutcome::Fallback) => {}
            (RestOutcome::Err(err), _) | (_, RestOutcome::Err(err)) => return Err(err),
        }
    }
    Ok(view_cli(slug, run_id).await?.into_detail())
}

async fn view_cli(slug: &str, run_id: u64) -> Result<ApiRun> {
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

pub(crate) async fn run_summary_with_client(
    provided: Option<&Client>,
    slug: &str,
    run_id: u64,
) -> Result<RunSummary> {
    check_slug(slug)?;
    if let Some((client, base, token)) = rest_ctx(provided).await {
        match view_summary_rest(&client, &base, &token, slug, run_id).await {
            RestOutcome::Ok(summary) => return Ok(summary),
            RestOutcome::Forbidden | RestOutcome::Fallback => {}
            RestOutcome::Err(err) => return Err(err),
        }
    }
    Ok(view_cli(slug, run_id).await?.into_detail().summary)
}

async fn artifacts_with_client(
    provided: Option<&Client>,
    slug: &str,
    run_id: u64,
) -> Result<Vec<ArtifactInfo>> {
    #[derive(Deserialize)]
    struct Page {
        artifacts: Vec<ArtifactInfo>,
    }
    if let Some((client, base, token)) = rest_ctx(provided).await {
        if let Ok(origin) = Url::parse(&format!(
            "{base}/repos/{slug}/actions/runs/{run_id}/artifacts?per_page=100"
        )) {
            let mut items = Vec::new();
            let mut next_url = Some(origin.clone());
            let mut fallback = false;
            let mut err_out = None;
            while let Some(page_url) = next_url {
                match rest_get_json::<Page>(&client, &token, &page_url).await {
                    RestOutcome::Ok((page, headers)) => {
                        items.extend(page.artifacts);
                        next_url = parse_next_link(&headers, &origin);
                    }
                    RestOutcome::Forbidden | RestOutcome::Fallback => {
                        fallback = true;
                        break;
                    }
                    RestOutcome::Err(err) => {
                        err_out = Some(err);
                        break;
                    }
                }
            }
            if let Some(err) = err_out {
                return Err(err);
            }
            if !fallback {
                return Ok(items);
            }
        }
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
    fetch_run_detail_with_client(None, slug, run_id, include_logs).await
}

pub(crate) async fn fetch_run_detail_with_client(
    provided: Option<&Client>,
    slug: &str,
    run_id: u64,
    include_logs: bool,
) -> Result<RunDetail> {
    check_slug(slug)?;
    let aggregate_logs = async {
        if include_logs {
            logs(slug, run_id).await
        } else {
            Ok(Vec::new())
        }
    };
    let (mut detail, artifacts, aggregate) = tokio::try_join!(
        view_with_jobs_with_client(provided, slug, run_id),
        artifacts_with_client(provided, slug, run_id),
        async { Ok(aggregate_logs.await) }
    )?;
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
    fetch_run_telemetry_with_client(None, slug, run_id).await
}

pub(crate) async fn fetch_run_telemetry_with_client(
    provided: Option<&Client>,
    slug: &str,
    run_id: u64,
) -> Result<RunDetail> {
    check_slug(slug)?;
    let (mut detail, artifacts) = tokio::try_join!(
        view_with_jobs_with_client(provided, slug, run_id),
        artifacts_with_client(provided, slug, run_id)
    )?;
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

/// Poll jobs and steps every three seconds. On REST, polls summary every tick and fetches
/// jobs on the first tick, every 3rd tick, status transitions, and completion.
pub async fn watch_run(
    slug: &str,
    run_id: u64,
    on_progress: impl FnMut(&RunDetail),
) -> Result<RunDetail> {
    watch_run_with_client(None, slug, run_id, on_progress).await
}

pub(crate) async fn watch_run_with_client(
    provided: Option<&Client>,
    slug: &str,
    run_id: u64,
    mut on_progress: impl FnMut(&RunDetail),
) -> Result<RunDetail> {
    let deadline = Instant::now() + Duration::from_secs(6 * 60 * 60);
    let mut tick: u64 = 0;
    let mut prev_status: Option<RunStatus> = None;
    let mut cached_jobs: Vec<JobDetail> = Vec::new();
    loop {
        let detail = if let Some((client, base, token)) = rest_ctx(provided).await {
            match view_summary_rest(&client, &base, &token, slug, run_id).await {
                RestOutcome::Ok(summary) => {
                    let completed = summary.status.is_finished();
                    let need_jobs = tick == 0
                        || tick.is_multiple_of(3)
                        || prev_status != Some(summary.status)
                        || completed;
                    if need_jobs {
                        match view_jobs_rest(&client, &base, &token, slug, run_id).await {
                            RestOutcome::Ok(jobs) => cached_jobs = jobs,
                            RestOutcome::Forbidden | RestOutcome::Fallback => {
                                return watch_run_cli(slug, run_id, deadline, on_progress).await;
                            }
                            RestOutcome::Err(err) => return Err(err),
                        }
                    }
                    prev_status = Some(summary.status);
                    RunDetail {
                        summary,
                        jobs: cached_jobs.clone(),
                        ..RunDetail::default()
                    }
                }
                RestOutcome::Forbidden | RestOutcome::Fallback => {
                    return watch_run_cli(slug, run_id, deadline, on_progress).await;
                }
                RestOutcome::Err(err) => return Err(err),
            }
        } else {
            return watch_run_cli(slug, run_id, deadline, on_progress).await;
        };
        let completed = detail.summary.status.is_finished();
        on_progress(&detail);
        if completed {
            return Ok(detail);
        }
        if Instant::now() >= deadline {
            bail!("Timed out watching GitHub run {run_id}");
        }
        tick += 1;
        sleep(Duration::from_secs(3)).await;
    }
}

async fn watch_run_cli(
    slug: &str,
    run_id: u64,
    deadline: Instant,
    mut on_progress: impl FnMut(&RunDetail),
) -> Result<RunDetail> {
    loop {
        let run = view_cli(slug, run_id).await?;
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
    download_artifacts_to_mode(slug, run_id, artifact_name, out_dir, false).await
}

pub(crate) async fn download_artifacts_to_mode(
    slug: &str,
    run_id: u64,
    artifact_name: Option<&str>,
    out_dir: &Path,
    allow_replace: bool,
) -> Result<()> {
    check_slug(slug)?;
    let out_dir = std::path::absolute(out_dir)?;
    let existed = match config::symlink_free_metadata(&out_dir) {
        Ok(meta) => {
            if !meta.is_dir() {
                bail!("Artifact output path is not a directory");
            }
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error).context("Could not inspect artifact output directory"),
    };
    tokio::fs::create_dir_all(&out_dir)
        .await
        .context("Could not create the artifact output directory")?;
    config::symlink_free_metadata(&out_dir)?;
    let non_empty = tokio::fs::read_dir(&out_dir)
        .await?
        .next_entry()
        .await?
        .is_some();
    if non_empty && !allow_replace {
        bail!("Artifact output directory must be empty to avoid mixing runs");
    }
    let parent = out_dir
        .parent()
        .context("Expected an artifact output directory")?;
    let staging = tempfile::Builder::new()
        .prefix(&format!(".stratos-pull-{}-", std::process::id()))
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
    if existed && non_empty && allow_replace {
        let backup = parent.join(format!(
            ".stratos-old-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let staging_path = staging.keep();
        tokio::fs::rename(&out_dir, &backup)
            .await
            .context("Could not move existing vault directory aside")?;
        if let Err(error) = tokio::fs::rename(&staging_path, &out_dir).await {
            let _ = tokio::fs::rename(&backup, &out_dir).await;
            let _ = tokio::fs::remove_dir_all(&staging_path).await;
            return Err(error).context("Could not move downloaded artifacts into vault directory");
        }
        let _ = tokio::fs::remove_dir_all(&backup).await;
        return Ok(());
    }
    // On Unix rename replaces the empty destination and fails if another pull filled it.
    #[cfg(not(unix))]
    tokio::fs::remove_dir(&out_dir).await?;
    let staging_path = staging.keep();
    if let Err(error) = tokio::fs::rename(&staging_path, &out_dir).await {
        let _ = tokio::fs::remove_dir_all(&staging_path).await;
        return Err(error).context("Could not move downloaded artifacts into the output directory");
    }
    Ok(())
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

    #[tokio::test]
    async fn rest_endpoints_parse_runs_actors_jobs_secrets_visibility_and_link_pagination(
    ) -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let base = format!("http://{addr}");
        let base_srv = base.clone();
        let server = tokio::spawn(async move {
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or_default();
                let (status, extra_hdr, body) = if first_line.starts_with("GET /user ") {
                    ("200 OK", String::new(), r#"{"login":"octocat"}"#.to_owned())
                } else if first_line.starts_with("GET /repos/example/demo ") {
                    (
                        "200 OK",
                        String::new(),
                        r#"{"visibility":"private","private":true}"#.to_owned(),
                    )
                } else if first_line.starts_with("GET /repos/example/demo/actions/secrets") {
                    (
                        "200 OK",
                        String::new(),
                        r#"{"secrets":[{"name":"HUB_S3_ENDPOINT"},{"name":"HUB_S3_BUCKET"},{"name":"HUB_S3_KEY_ID"},{"name":"HUB_S3_SECRET"}]}"#.to_owned(),
                    )
                } else if first_line
                    .starts_with("GET /repos/example/demo/actions/workflows/hub-rust.yml/runs")
                {
                    (
                        "200 OK",
                        String::new(),
                        r#"{"workflow_runs":[{"id":77,"name":"rust","head_branch":"main","event":"workflow_dispatch","status":"completed","conclusion":"success","html_url":"https://github.com/example/demo/actions/runs/77","actor":{"login":"octocat"}}]}"#.to_owned(),
                    )
                } else if first_line
                    .starts_with("GET /repos/example/demo/actions/runs/77/artifacts?page=2")
                {
                    (
                        "200 OK",
                        String::new(),
                        r#"{"artifacts":[{"id":2,"name":"second","size_in_bytes":20,"expired":false}]}"#.to_owned(),
                    )
                } else if first_line
                    .starts_with("GET /repos/example/demo/actions/runs/77/artifacts")
                {
                    (
                        "200 OK",
                        format!(
                            "Link: <{base_srv}/repos/example/demo/actions/runs/77/artifacts?page=2>; rel=\"next\"\r\n"
                        ),
                        r#"{"artifacts":[{"id":1,"name":"first","size_in_bytes":10,"expired":false}]}"#.to_owned(),
                    )
                } else if first_line.starts_with("GET /repos/example/demo/actions/runs/77/jobs") {
                    (
                        "200 OK",
                        String::new(),
                        r#"{"jobs":[{"id":9,"name":"build","status":"completed","conclusion":"success","steps":[{"number":1,"name":"Test","status":"completed","conclusion":"success"}]}]}"#.to_owned(),
                    )
                } else if first_line.starts_with("GET /repos/example/demo/actions/runs/77 ") {
                    (
                        "200 OK",
                        String::new(),
                        r#"{"id":77,"name":"rust","status":"completed","conclusion":"success","head_branch":"main"}"#.to_owned(),
                    )
                } else {
                    ("404 Not Found", String::new(), "{}".to_owned())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        });

        let client = crate::r2::client()?;
        let token = SecretValue::new("test-rest-token");
        assert_eq!(
            check_auth_rest(&client, &base, &token).await,
            Ok((true, Some("octocat".into())))
        );
        assert_eq!(
            fetch_repo_visibility_rest(&client, &base, &token, "example/demo").await,
            Some(RepoVisibility::Private)
        );
        let secrets = fetch_repo_secrets_rest(&client, &base, &token, "example/demo")
            .await
            .unwrap();
        assert_eq!(secrets.state, SecretState::ConfiguredHub);
        let runs = match list_runs_rest(
            &client,
            &base,
            &token,
            "example/demo",
            10,
            &["--workflow", "hub-rust.yml", "--branch", "main"],
        )
        .await
        {
            RestOutcome::Ok(runs) => runs,
            _ => panic!("expected REST runs"),
        };
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].summary.id, 77);
        assert_eq!(runs[0].actor.as_deref(), Some("octocat"));
        // Paginated artifacts via Link header
        let origin = Url::parse(&format!(
            "{base}/repos/example/demo/actions/runs/77/artifacts?per_page=100"
        ))?;
        #[derive(Deserialize)]
        struct ArtPage {
            artifacts: Vec<ArtifactInfo>,
        }
        let mut arts = Vec::new();
        let mut next = Some(origin.clone());
        while let Some(u) = next {
            match rest_get_json::<ArtPage>(&client, &token, &u).await {
                RestOutcome::Ok((p, h)) => {
                    arts.extend(p.artifacts);
                    next = parse_next_link(&h, &origin);
                }
                _ => panic!("expected artifact page"),
            }
        }
        assert_eq!(arts.len(), 2);
        assert_eq!(arts[1].name, "second");
        match view_summary_rest(&client, &base, &token, "example/demo", 77).await {
            RestOutcome::Ok(s) => assert_eq!(s.status, RunStatus::Success),
            _ => panic!("expected run summary"),
        }
        match view_jobs_rest(&client, &base, &token, "example/demo", 77).await {
            RestOutcome::Ok(j) => assert_eq!(j[0].steps[0].name, "Test"),
            _ => panic!("expected run jobs"),
        }
        server.await?;
        Ok(())
    }
}

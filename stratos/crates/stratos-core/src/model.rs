//! Serializable data shared by CLI and graphical clients. No credential values belong here.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ecosystem {
    MinecraftMod,
    Rust,
    CppCmake,
    CppMakefile,
    MultiJob,
    #[default]
    Unknown,
}

impl Ecosystem {
    pub fn tag(self) -> &'static str {
        match self {
            Self::MinecraftMod => "mc",
            Self::Rust => "rust",
            Self::CppCmake | Self::CppMakefile => "cpp",
            Self::MultiJob => "multi-job",
            Self::Unknown => "unknown",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::MinecraftMod => "Minecraft Mod",
            Self::Rust => "Rust",
            Self::CppCmake => "C++ CMake",
            Self::CppMakefile => "C++ Make",
            Self::MultiJob => "Multi-job pipeline",
            Self::Unknown => "Unknown project",
        }
    }
}

impl fmt::Display for Ecosystem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.display_name())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolchainInfo {
    pub summary: String,
    pub mc_version: Option<String>,
    pub loader: Option<String>,
    pub loader_version: Option<String>,
    pub gradle_version: Option<String>,
    pub java_version: Option<String>,
    pub warmpack_fingerprint: Option<String>,
    pub warmpack_in_r2: Option<bool>,
    pub assets_key: Option<String>,
    pub assets_in_r2: Option<bool>,
    pub rust_msrv: Option<String>,
    pub rust_workspace_members: usize,
    pub is_embedded: bool,
    pub has_gui_deps: bool,
    pub detected_apt_deps: Vec<String>,
    pub mod_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toolchain_file: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GitInfo {
    pub is_git_repo: bool,
    pub root: PathBuf,
    pub branch: Option<String>,
    pub commit_short: Option<String>,
    pub dirty_files: usize,
    pub ahead: u32,
    pub behind: u32,
    pub remote_slug: Option<String>,
    pub remote_url: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepoVisibility {
    Public,
    Private,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkflowKind {
    HubBuild,
    HubWarm,
    HubHeadless,
    HubRust,
    HubCpp,
    CustomMultiJob,
    #[default]
    CustomOther,
}

impl WorkflowKind {
    pub fn file_name(self) -> Option<&'static str> {
        match self {
            Self::HubBuild => Some("hub-build.yml"),
            Self::HubWarm => Some("hub-warm.yml"),
            Self::HubHeadless => Some("hub-headless.yml"),
            Self::HubRust => Some("hub-rust.yml"),
            Self::HubCpp => Some("hub-cpp.yml"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkflowFile {
    pub file_name: String,
    pub display_name: String,
    pub kind: WorkflowKind,
    pub uses_hub_v1: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SecretState {
    ConfiguredHub,
    ConfiguredLegacyMc,
    NotFoundRepoLevel,
    #[default]
    UnknownNoRemote,
    Unavailable,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretStatus {
    pub state: SecretState,
    pub present_keys: Vec<String>,
    pub note: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CacheBackend {
    R2,
    LocalFallback,
    GradleRemote,
    Disabled,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheMetric {
    pub backend: CacheBackend,
    pub hits: u64,
    pub misses: u64,
    pub hit_rate_pct: Option<f64>,
    pub config_cache_reused: Option<bool>,
    pub summary_label: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunStatus {
    Queued,
    InProgress,
    Success,
    Failure,
    Cancelled,
    Skipped,
    #[default]
    Unknown,
}

impl RunStatus {
    pub fn is_failure(self) -> bool {
        matches!(self, Self::Failure | Self::Cancelled | Self::Skipped)
    }

    pub fn is_finished(self) -> bool {
        matches!(
            self,
            Self::Success | Self::Failure | Self::Cancelled | Self::Skipped
        )
    }
}

impl fmt::Display for RunStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Queued => "queued",
            Self::InProgress => "in progress",
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
            Self::Unknown => "unknown",
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RunSummary {
    pub id: u64,
    pub workflow_name: String,
    pub display_title: String,
    pub branch: String,
    pub event: String,
    pub status: RunStatus,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub duration_secs: Option<u64>,
    pub url: String,
    pub cache_metric: Option<CacheMetric>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RunStepInfo {
    pub name: String,
    pub status: RunStatus,
    pub number: u32,
    pub duration_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RunDetail {
    pub summary: RunSummary,
    pub jobs: Vec<JobDetail>,
    pub log_lines: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_total_lines: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_truncated: Option<bool>,
    pub extracted_cache: Option<CacheMetric>,
    pub artifacts: Vec<ArtifactInfo>,
}

impl RunDetail {
    /// Trim `log_lines` to keep Agent JSON output compact while preserving failure context.
    /// Cache metrics (`extracted_cache`) are already parsed before this runs.
    pub fn apply_log_tail(&mut self, tail: usize, full: bool) {
        let total = self.log_lines.len();
        self.log_total_lines = Some(total);
        if full || total <= tail {
            self.log_truncated = Some(false);
            return;
        }
        self.log_truncated = Some(true);
        if tail == 0 {
            self.log_lines.clear();
            return;
        }

        let is_failure =
            self.summary.status.is_failure() || self.jobs.iter().any(|job| job.status.is_failure());
        if !is_failure {
            self.log_lines.drain(..total - tail);
            return;
        }

        let selected = select_failure_indices(&self.jobs, &self.log_lines, tail);
        let original = std::mem::take(&mut self.log_lines);
        let mut slots: Vec<Option<String>> = original.into_iter().map(Some).collect();
        self.log_lines = selected
            .into_iter()
            .filter_map(|idx| slots.get_mut(idx)?.take())
            .collect();
    }
}

fn select_failure_indices(jobs: &[JobDetail], lines: &[String], limit: usize) -> Vec<usize> {
    let total = lines.len();
    let failed_steps: Vec<&str> = jobs
        .iter()
        .flat_map(|job| job.steps.iter())
        .filter(|step| step.status == RunStatus::Failure && !step.name.is_empty())
        .map(|step| step.name.as_str())
        .collect();

    if !failed_steps.is_empty() {
        let matched: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter_map(|(idx, line)| {
                let step = line.split('\t').nth(1)?;
                failed_steps.contains(&step).then_some(idx)
            })
            .collect();
        if !matched.is_empty() {
            if matched.len() >= limit {
                return matched[matched.len() - limit..].to_vec();
            }
            let mut picked = std::collections::BTreeSet::new();
            picked.extend(matched);
            for idx in (0..total).rev() {
                if picked.len() >= limit {
                    break;
                }
                picked.insert(idx);
            }
            return picked.into_iter().collect();
        }
    }

    if let Some(last_err) = lines.iter().rposition(|line| is_error_log_line(line)) {
        let tail_keep = (limit / 4).clamp(10, 30).min(limit);
        let err_budget = limit.saturating_sub(tail_keep);
        let err_start = last_err.saturating_sub(err_budget / 2);
        let err_end = (err_start + err_budget).min(total);
        let tail_start = total.saturating_sub(tail_keep);
        if err_end >= tail_start {
            return (total.saturating_sub(limit)..total).collect();
        }
        let mut picked: Vec<usize> = (err_start..err_end).collect();
        picked.extend(tail_start..total);
        return picked;
    }

    (total.saturating_sub(limit)..total).collect()
}

fn is_error_log_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    [
        "##[error]",
        "error:",
        "error[",
        "fatal error:",
        "cmake error",
        "undefined reference",
        "ld returned 1",
        "panicked at",
        "build failed",
        "test result: failed",
        "traceback (most recent call last)",
        "process completed with exit code",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct JobDetail {
    pub id: u64,
    pub name: String,
    pub status: RunStatus,
    pub steps: Vec<RunStepInfo>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ArtifactInfo {
    pub id: u64,
    pub name: String,
    #[serde(alias = "size_in_bytes")]
    pub size_bytes: u64,
    pub expired: bool,
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectSnapshot {
    pub name: String,
    pub path: PathBuf,
    pub ecosystem: Ecosystem,
    pub toolchain: ToolchainInfo,
    pub git: GitInfo,
    pub visibility: RepoVisibility,
    pub workflows: Vec<WorkflowFile>,
    pub is_onboarded: bool,
    pub has_headless: bool,
    pub has_custom_pipeline: bool,
    pub secrets: SecretStatus,
    pub recent_runs: Vec<RunSummary>,
    pub advice: Vec<String>,
    pub refreshed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct R2PrefixStat {
    pub prefix: String,
    pub label: String,
    pub bytes: u64,
    pub objects: u64,
    pub pct_of_quota: f64,
    pub pct_of_used: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct R2PackEntry {
    pub key: String,
    pub kind: String,
    pub fingerprint_or_key: String,
    pub bytes: u64,
    pub last_modified: Option<DateTime<Utc>>,
}

pub const R2_QUOTA_BYTES: u64 = 10_000_000_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct R2UsageReport {
    pub quota_bytes: u64,
    pub total_bytes: u64,
    pub total_objects: u64,
    pub used_pct: f64,
    pub prefixes: Vec<R2PrefixStat>,
    pub packs: Vec<R2PackEntry>,
    pub fetched_at: DateTime<Utc>,
    pub from_cache: bool,
    pub bucket_configured: bool,
    pub warning: Option<String>,
}

impl Default for R2UsageReport {
    fn default() -> Self {
        Self {
            quota_bytes: R2_QUOTA_BYTES,
            total_bytes: 0,
            total_objects: 0,
            used_pct: 0.0,
            prefixes: Vec::new(),
            packs: Vec::new(),
            fetched_at: Utc::now(),
            from_cache: false,
            bucket_configured: false,
            warning: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct OnboardRequest {
    pub dir: PathBuf,
    pub kind: Option<String>,
    pub with_headless: bool,
    pub headless_prefix: Option<String>,
    pub no_secrets: bool,
    pub commit: bool,
    pub dry_run: bool,
    pub tasks: Option<String>,
    pub project_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub_repo: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct OnboardResult {
    pub dry_run: bool,
    pub success: bool,
    pub detected_kind: String,
    pub planned_files: Vec<String>,
    pub output: String,
    pub multi_job_advice: Option<String>,
    pub warmpack_in_r2: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DispatchRequest {
    pub dir: PathBuf,
    pub workflow: Option<String>,
    pub ref_branch: Option<String>,
    pub release: bool,
    pub warm: bool,
    pub push_first: bool,
    pub inputs: Vec<(String, String)>,
    pub watch: bool,
    pub pull_dir: Option<PathBuf>,
    #[serde(default)]
    pub pull_to_vault: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DispatchResult {
    pub repo_slug: String,
    pub workflow: String,
    pub ref_branch: String,
    pub run_id: Option<u64>,
    pub run_url: Option<String>,
    pub status: RunStatus,
    pub duration_secs: Option<u64>,
    pub cache_metric: Option<CacheMetric>,
    pub pulled: Option<PullResult>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HeadlessRequest {
    pub dir: PathBuf,
    pub scenarios: Vec<String>,
    pub props: Vec<String>,
    pub ref_branch: Option<String>,
    pub artifact_name: Option<String>,
    pub push_first: bool,
    pub watch: bool,
    pub pull_dir: Option<PathBuf>,
    #[serde(default)]
    pub pull_to_vault: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ScenarioCheck {
    pub name: String,
    pub passed: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ScenarioVerdict {
    pub name: String,
    pub passed: bool,
    pub status: String,
    pub completion: Option<bool>,
    pub checks_total: usize,
    pub checks_passed: usize,
    #[serde(default)]
    pub checks: Vec<ScenarioCheck>,
    pub failed_checks: Vec<String>,
    pub screenshots: Vec<PathBuf>,
    pub json_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HeadlessSummary {
    pub overall_pass: bool,
    pub scenarios_total: usize,
    pub scenarios_passed: usize,
    pub checks_total: usize,
    pub checks_passed: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HeadlessReport {
    pub overall_pass: bool,
    pub scenarios: Vec<ScenarioVerdict>,
    pub all_screenshots: Vec<PathBuf>,
    pub summary_json_path: Option<PathBuf>,
    pub raw_dir: PathBuf,
}

impl HeadlessReport {
    pub fn summary(&self) -> HeadlessSummary {
        HeadlessSummary {
            overall_pass: self.overall_pass,
            scenarios_total: self.scenarios.len(),
            scenarios_passed: self.scenarios.iter().filter(|s| s.passed).count(),
            checks_total: self.scenarios.iter().map(|s| s.checks_total).sum(),
            checks_passed: self.scenarios.iter().map(|s| s.checks_passed).sum(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PullResult {
    pub run_id: u64,
    pub out_dir: PathBuf,
    pub files: Vec<PathBuf>,
    pub headless_report: Option<HeadlessReport>,
    #[serde(default)]
    pub cache_metric: Option<CacheMetric>,
}

/// Variants are ordered by their priority in a bundle's file list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ArtifactFileKind {
    Image,
    ReportJson,
    ModJar,
    Firmware,
    Binary,
    Archive,
    Log,
    Text,
    #[default]
    Other,
}

impl ArtifactFileKind {
    pub fn is_text_readable(self) -> bool {
        matches!(self, Self::ReportJson | Self::Log | Self::Text)
    }
}

impl fmt::Display for ArtifactFileKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Image => "Image",
            Self::ReportJson => "JSON report",
            Self::ModJar => "Mod JAR",
            Self::Firmware => "Firmware",
            Self::Binary => "Binary",
            Self::Archive => "Archive",
            Self::Log => "Log",
            Self::Text => "Text",
            Self::Other => "Other",
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ArtifactFileEntry {
    pub path: PathBuf,
    pub rel_path: String,
    pub name: String,
    pub kind: ArtifactFileKind,
    pub size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ArtifactBundle {
    pub id: String,
    pub project_name: String,
    pub project_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub run_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_url: Option<String>,
    pub root_dir: PathBuf,
    pub exists: bool,
    pub pulled_at: DateTime<Utc>,
    pub source: String,
    pub total_files: usize,
    pub total_bytes: u64,
    pub image_count: usize,
    pub report_count: usize,
    pub log_count: usize,
    pub binary_count: usize,
    pub files: Vec<ArtifactFileEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headless_summary: Option<HeadlessSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headless_report: Option<HeadlessReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_metric: Option<CacheMetric>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ArtifactTextPreview {
    pub path: PathBuf,
    pub name: String,
    pub kind: ArtifactFileKind,
    pub content: String,
    pub total_bytes: u64,
    pub truncated: bool,
    pub line_count: usize,
    pub is_pretty_json: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RegisterBundleMeta {
    pub project_path: PathBuf,
    pub project_name: String,
    pub repo_slug: Option<String>,
    pub workflow: Option<String>,
    pub branch: Option<String>,
    pub run_id: u64,
    pub run_url: Option<String>,
    pub root_dir: PathBuf,
    pub source: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HubHealth {
    pub hub_root: Option<PathBuf>,
    pub hub_valid: bool,
    pub env_file_present: bool,
    pub env_file_mode_octal: Option<String>,
    pub env_keys_present: Vec<String>,
    pub env_keys_missing: Vec<String>,
    pub gh_installed: bool,
    pub gh_authenticated: bool,
    pub gh_account: Option<String>,
    pub git_installed: bool,
    pub r2_reachable: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PoolEntry {
    pub path: PathBuf,
    pub label: Option<String>,
    pub pinned: bool,
    pub added_at: DateTime<Utc>,
}

impl Default for PoolEntry {
    fn default() -> Self {
        Self {
            path: PathBuf::new(),
            label: None,
            pinned: false,
            added_at: Utc::now(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StratosConfig {
    pub hub_root: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hub_repo: Option<String>,
    pub scan_roots: Vec<PathBuf>,
    pub projects: Vec<PoolEntry>,
    pub ignored_projects: Vec<PathBuf>,
    pub r2_cache_ttl_secs: u64,
    pub theme: Option<String>,
}

impl Default for StratosConfig {
    fn default() -> Self {
        Self {
            hub_root: None,
            hub_repo: None,
            scan_roots: Vec::new(),
            projects: Vec::new(),
            ignored_projects: Vec::new(),
            r2_cache_ttl_secs: 300,
            theme: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_tail_keeps_last_lines_for_success_and_honors_full() {
        let lines: Vec<String> = (0..300).map(|i| format!("line-{i}")).collect();
        let mut detail = RunDetail {
            summary: RunSummary {
                status: RunStatus::Success,
                ..RunSummary::default()
            },
            log_lines: lines.clone(),
            ..RunDetail::default()
        };
        detail.apply_log_tail(120, false);
        assert_eq!(detail.log_total_lines, Some(300));
        assert_eq!(detail.log_truncated, Some(true));
        assert_eq!(detail.log_lines.len(), 120);
        assert_eq!(detail.log_lines.first().unwrap(), "line-180");
        assert_eq!(detail.log_lines.last().unwrap(), "line-299");

        let mut full_detail = RunDetail {
            summary: RunSummary {
                status: RunStatus::Success,
                ..RunSummary::default()
            },
            log_lines: lines,
            ..RunDetail::default()
        };
        full_detail.apply_log_tail(120, true);
        assert_eq!(full_detail.log_total_lines, Some(300));
        assert_eq!(full_detail.log_truncated, Some(false));
        assert_eq!(full_detail.log_lines.len(), 300);
    }

    #[test]
    fn log_tail_prioritizes_failed_step_over_post_job_noise() {
        let mut lines = Vec::new();
        for i in 0..80 {
            lines.push(format!("build\tCheckout\t2026-01-01T00:00:00Z setup {i}"));
        }
        for i in 0..40 {
            lines.push(format!("build\tCompile\t2026-01-01T00:01:00Z compiler fail {i}"));
        }
        for i in 0..200 {
            lines.push(format!("build\tPost Checkout\t2026-01-01T00:02:00Z cleanup {i}"));
        }
        let mut detail = RunDetail {
            summary: RunSummary {
                status: RunStatus::Failure,
                ..RunSummary::default()
            },
            jobs: vec![JobDetail {
                name: "build".into(),
                status: RunStatus::Failure,
                steps: vec![
                    RunStepInfo {
                        name: "Checkout".into(),
                        status: RunStatus::Success,
                        ..RunStepInfo::default()
                    },
                    RunStepInfo {
                        name: "Compile".into(),
                        status: RunStatus::Failure,
                        ..RunStepInfo::default()
                    },
                ],
                ..JobDetail::default()
            }],
            log_lines: lines,
            ..RunDetail::default()
        };
        detail.apply_log_tail(60, false);
        assert_eq!(detail.log_total_lines, Some(320));
        assert_eq!(detail.log_truncated, Some(true));
        assert_eq!(detail.log_lines.len(), 60);
        // All 40 failed-step lines are preserved even though 200 cleanup lines followed them
        let compile_lines = detail
            .log_lines
            .iter()
            .filter(|line| line.contains("\tCompile\t"))
            .count();
        assert_eq!(compile_lines, 40);
        assert!(detail.log_lines.last().unwrap().contains("cleanup 199"));
    }

    #[test]
    fn log_tail_centers_error_window_when_logs_have_no_step_tabs() {
        let mut lines: Vec<String> = (0..400).map(|i| format!("plain log {i}")).collect();
        lines[120] = "src/main.cpp:42:5: error: 'Eigen' was not declared".into();
        let mut detail = RunDetail {
            summary: RunSummary {
                status: RunStatus::Failure,
                ..RunSummary::default()
            },
            log_lines: lines,
            ..RunDetail::default()
        };
        detail.apply_log_tail(80, false);
        assert_eq!(detail.log_lines.len(), 80);
        assert!(detail
            .log_lines
            .iter()
            .any(|line| line.contains("error: 'Eigen' was not declared")));
        assert_eq!(detail.log_lines.last().unwrap(), "plain log 399");
    }
}

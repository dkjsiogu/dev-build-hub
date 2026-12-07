//! Bridge to the hub's workflow generator. Secrets are parsed as data, never sourced as shell.

use crate::{
    config::{is_hub_root, write_atomic},
    detect::{
        detect_project, detect_workflows, ecosystem_at, has_custom_pipeline, inspect_git, makefile,
        nested_builds,
    },
    github,
    model::{Ecosystem, OnboardRequest, OnboardResult, WorkflowKind},
    process::{capture, COMMAND_TIMEOUT, OUTPUT_LIMIT},
    r2,
    secrets::{load_env_file, sanitize_env, EnvValues, R2Credentials},
};
use anyhow::{bail, Context, Result};
use regex::Regex;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};
use tokio::process::Command;

static ANSI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").unwrap());

fn safe_yaml_scalar(value: &str) -> bool {
    !value.contains('\'') && !value.contains("${{") && !value.chars().any(char::is_control)
}

fn valid_project_path(path: &str) -> bool {
    !path.is_empty()
        && safe_yaml_scalar(path)
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
}

fn no_symlink(path: &Path, directory: bool) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.file_type().is_symlink()
                || (directory && !metadata.is_dir())
                || (!directory && !metadata.is_file()) =>
        {
            bail!("Unsafe workflow path: {}", path.display())
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn planned_files(kind: &str, headless: bool) -> Vec<String> {
    let names: &[WorkflowKind] = match (kind, headless) {
        ("mc", true) => &[
            WorkflowKind::HubBuild,
            WorkflowKind::HubWarm,
            WorkflowKind::HubHeadless,
        ],
        ("mc", false) => &[WorkflowKind::HubBuild, WorkflowKind::HubWarm],
        ("rust", _) => &[WorkflowKind::HubRust],
        ("cpp", _) => &[WorkflowKind::HubCpp],
        _ => &[],
    };
    names
        .iter()
        .filter_map(|kind| kind.file_name())
        .map(|name| format!(".github/workflows/{name}"))
        .collect()
}

pub(crate) fn pipeline_advice(kind: Ecosystem) -> String {
    let workflow = reusable_workflow(kind);
    format!("Keep your custom pipeline: call {workflow} from the existing build job with upload-artifacts: true and secrets: inherit; downstream jobs can download the build artifacts.")
}

fn reusable_workflow(kind: Ecosystem) -> &'static str {
    match kind {
        Ecosystem::Rust => "reusable-rust.yml@v1",
        Ecosystem::CppCmake | Ecosystem::CppMakefile => "reusable-cpp.yml@v1",
        Ecosystem::MinecraftMod => "reusable-build.yml@v1",
        _ => "reusable-cpp.yml@v1, reusable-rust.yml@v1, or reusable-build.yml@v1",
    }
}

pub(crate) fn preview_nested_pipeline(request: &OnboardRequest) -> Option<OnboardResult> {
    if request.project_path.is_some()
        || (!request.dry_run && request.kind.is_some())
        || ecosystem_at(&request.dir) != Ecosystem::Unknown
        || !has_custom_pipeline(&detect_workflows(&request.dir))
    {
        return None;
    }
    let nested = nested_builds(&request.dir);
    let advice = "Keep your existing pipeline: replace its build job with the matching dkjsiogu/dev-build-hub/.github/workflows/reusable-*.yml@v1, set with.project-path to the build directory, and use secrets: inherit. To preview a standalone workflow instead, pass --project-path <directory>.";
    let mut output =
        String::from("Custom multi-job CI detected; no workflows will be generated.\n");
    if nested.is_empty() {
        output.push_str("No supported build directories found within depth 3.\n");
    } else {
        output.push_str("Discovered build directories:\n");
        for (path, kind) in nested {
            output.push_str(&format!(
                "  {} → {}\n",
                path.display(),
                reusable_workflow(kind)
            ));
        }
    }
    output.push_str(advice);
    Some(OnboardResult {
        dry_run: true,
        success: true,
        detected_kind: Ecosystem::MultiJob.tag().into(),
        planned_files: Vec::new(),
        output,
        multi_job_advice: Some(advice.into()),
        warmpack_in_r2: None,
    })
}

fn inject_apt_packages(text: &str, detected: &[String]) -> String {
    if detected.is_empty() {
        return text.to_owned();
    }
    let trailing_newline = text.ends_with('\n');
    let mut out = String::with_capacity(text.len() + 64);
    for (idx, line) in text.lines().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let trimmed = line.trim_start();
        let indent = &line[..line.len() - trimmed.len()];
        if let Some(rest) = trimmed.strip_prefix("apt-packages:") {
            let value = rest.trim();
            if let Some(inner) = value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
                let mut merged: Vec<String> = inner
                    .split_ascii_whitespace()
                    .map(str::to_owned)
                    .collect();
                for pkg in detected {
                    if safe_yaml_scalar(pkg) && !merged.iter().any(|existing| existing == pkg) {
                        merged.push(pkg.clone());
                    }
                }
                out.push_str(&format!("{indent}apt-packages: '{}'", merged.join(" ")));
                continue;
            }
        }
        out.push_str(line);
    }
    if trailing_newline {
        out.push('\n');
    }
    out
}

fn generate_make_settings(text: &str, directory: &str, apt: &[String], embedded: bool) -> String {
    let mut output = String::new();
    let mut packages = apt.to_vec();
    packages.push("make".into());
    for line in text.lines() {
        let trimmed = line.trim_start();
        let indent = &line[..line.len() - trimmed.len()];
        if trimmed.starts_with("cmake-args:") {
            output.push_str(&format!(
                "{indent}custom-commands: 'make -C {directory} -j$(nproc)'\n"
            ));
            if embedded {
                output.push_str(&format!("{indent}use-lld: false\n"));
            }
        } else if trimmed.starts_with("run-ctest:") {
            output.push_str(&format!("{indent}run-ctest: false\n"));
        } else if trimmed.starts_with("apt-packages:") {
            output.push_str(&format!("{indent}apt-packages: '{}'\n", packages.join(" ")));
        } else if embedded && trimmed.starts_with("use-lld:") {
            continue;
        } else {
            output.push_str(line);
            output.push('\n');
        }
    }
    output
}

async fn configure_secrets(dir: &Path, kind: &str, values: &EnvValues, output: &mut String) {
    let Some(slug) = inspect_git(dir).await.remote_slug else {
        output.push_str("\nNo GitHub origin; skipped repository secrets.\n");
        return;
    };
    let get = |key| {
        values
            .get(key)
            .map(|value| value.expose())
            .filter(|value| !value.is_empty())
    };
    let mut bindings = vec![
        ("HUB_S3_ENDPOINT", get("R2_ENDPOINT")),
        ("HUB_S3_BUCKET", get("R2_BUCKET")),
        ("HUB_S3_KEY_ID", get("R2_ACCESS_KEY_ID")),
        ("HUB_S3_SECRET", get("R2_SECRET_ACCESS_KEY")),
    ];
    if kind == "mc" {
        let token = get("CACHE_TOKEN").and_then(|token| token.split_once(':'));
        bindings.extend([
            ("MC_HUB_CACHE_USER", token.map(|(user, _)| user)),
            ("MC_HUB_CACHE_PASS", token.map(|(_, password)| password)),
            ("MC_HUB_CC_KEY", get("MC_HUB_CC_KEY")),
        ]);
    }
    for (key, value) in bindings {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            if github::set_secret(&slug, key, value).await {
                output.push_str(&format!("\nConfigured {key}."));
            } else {
                output.push_str(&format!(
                    "\nCould not configure {key}; check repository permissions."
                ));
            }
        }
    }
    output.push('\n');
}

async fn commit_generated(dir: &Path, files: &[String]) -> Result<()> {
    let execute = |args: &[&str]| {
        let mut command = Command::new("git");
        command
            .current_dir(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0");
        command
    };
    let paths: Vec<_> = files.iter().map(String::as_str).collect();
    let mut add = vec!["add", "--"];
    add.extend(&paths);
    capture(
        execute(&add),
        "git add workflows",
        COMMAND_TIMEOUT,
        OUTPUT_LIMIT,
        None,
    )
    .await?
    .checked("git add workflows")?;
    let mut diff = vec!["diff", "--cached", "--quiet", "--"];
    diff.extend(&paths);
    let diff = capture(
        execute(&diff),
        "git diff workflows",
        COMMAND_TIMEOUT,
        OUTPUT_LIMIT,
        None,
    )
    .await?;
    if diff.status.code() == Some(1) {
        let mut commit = vec!["commit", "--only", "-m", "ci: onboard dev-build-hub", "--"];
        commit.extend(&paths);
        capture(
            execute(&commit),
            "git commit workflows",
            COMMAND_TIMEOUT,
            OUTPUT_LIMIT,
            None,
        )
        .await?
        .checked("git commit workflows")?;
    } else {
        diff.checked("git diff workflows")?;
    }
    capture(
        execute(&["push"]),
        "git push",
        Duration::from_secs(120),
        OUTPUT_LIMIT,
        None,
    )
    .await?
    .checked("git push")?;
    Ok(())
}

/// Generate or preview consumer workflows. The script only generates YAML; Rust handles
/// credential transfer and optional Git operations without shell evaluation.
pub async fn onboard(hub_root: &Path, request: OnboardRequest) -> Result<OnboardResult> {
    onboard_with_client(hub_root, request, None).await
}

pub(crate) async fn onboard_with_client(
    hub_root: &Path,
    mut request: OnboardRequest,
    client: Option<&reqwest::Client>,
) -> Result<OnboardResult> {
    let dir = request
        .dir
        .canonicalize()
        .context("Could not open onboarding directory")?;
    request.dir = dir.clone();
    if let Some(preview) = preview_nested_pipeline(&request) {
        return Ok(preview);
    }
    if !is_hub_root(hub_root) {
        bail!("Invalid hub root; configure one with stratos config set-hub");
    }
    let project_path = request.project_path.as_deref().unwrap_or(".");
    if !valid_project_path(project_path) {
        bail!("Project path must be a safe relative path inside the repository");
    }
    let project = dir
        .join(project_path)
        .canonicalize()
        .context("Could not open build directory")?;
    if !project.starts_with(&dir) || !project.is_dir() {
        bail!("Build directory must be inside the repository");
    }
    let name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| safe_yaml_scalar(name))
        .context("Project directory name cannot be represented safely in workflow YAML")?;
    if request.with_headless && name.contains(['"', '\\']) {
        bail!("Unsafe headless artifact name");
    }
    let (ecosystem, toolchain) = detect_project(&project);
    let kind = request.kind.as_deref().unwrap_or_else(|| ecosystem.tag());
    if !matches!(kind, "mc" | "rust" | "cpp") {
        bail!("No supported project found; specify --kind mc, rust, or cpp");
    }
    if kind != "mc"
        && (request.with_headless || request.headless_prefix.is_some() || request.tasks.is_some())
    {
        bail!("Headless and Gradle options require a Minecraft project");
    }
    let planned_files = planned_files(kind, request.with_headless);
    if !request.dry_run {
        no_symlink(&dir.join(".github"), true)?;
        no_symlink(&dir.join(".github/workflows"), true)?;
        for file in &planned_files {
            no_symlink(&dir.join(file), false)?;
        }
    }
    let multi_job_advice =
        has_custom_pipeline(&detect_workflows(&dir)).then(|| pipeline_advice(ecosystem));
    let make_directory = if kind == "cpp" && !project.join("CMakeLists.txt").is_file() {
        makefile(&project).map(|name| if name == "gcc/Makefile" { "gcc" } else { "." })
    } else {
        None
    };
    let staging = make_directory.map(|_| tempfile::tempdir()).transpose()?;
    let target = if let Some(staging) = &staging {
        let target = staging.path().join(name);
        let staged_project: PathBuf = Path::new(project_path)
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part),
                _ => None,
            })
            .collect();
        fs::create_dir_all(target.join(staged_project))
            .context("Could not stage the Makefile workflow")?;
        target
    } else {
        dir.clone()
    };
    let mut command = Command::new("bash");
    command
        .args(["--noprofile", "--norc"])
        .arg(hub_root.join("tools/onboard.sh"))
        .arg("--dir")
        .arg(&target)
        .args([
            "--kind",
            kind,
            "--project-path",
            project_path,
            "--no-secrets",
            "--secrets-from",
        ])
        .arg(hub_root)
        .env_remove("BASH_ENV")
        .env_remove("ENV")
        .env_remove("SHELLOPTS")
        .env("LC_ALL", "C");
    if let Some(tasks) = &request.tasks {
        if !safe_yaml_scalar(tasks) {
            bail!("Gradle tasks contain unsupported characters");
        }
        command.args(["--tasks", tasks]);
    }
    if kind == "mc" {
        let loader = toolchain
            .loader
            .as_deref()
            .unwrap_or("unknown")
            .to_ascii_lowercase();
        let scope = format!(
            "mc{}-{loader}{}",
            toolchain.mc_version.as_deref().unwrap_or("x"),
            toolchain.loader_version.as_deref().unwrap_or_default()
        );
        if !safe_yaml_scalar(&scope) {
            bail!("Gradle version metadata cannot be represented safely in workflow YAML");
        }
        command.args([
            "--java",
            toolchain.java_version.as_deref().unwrap_or("21"),
            "--scope",
            &scope,
        ]);
    }
    if request.with_headless {
        let prefix = request
            .headless_prefix
            .as_deref()
            .or(toolchain.mod_id.as_deref())
            .unwrap_or_default();
        if !prefix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        {
            bail!("Invalid headless property prefix");
        }
        command.arg("--with-headless");
        if !prefix.is_empty() {
            command.arg(prefix);
        }
    }
    if request.dry_run && staging.is_none() {
        command.arg("--dry-run");
    }
    let env_path = hub_root.join(".env.local");
    let (values, invalid_env) = if !request.no_secrets && env_path.is_file() {
        match load_env_file(&env_path) {
            Ok(values) => (values, false),
            Err(_) => (EnvValues::new(), true),
        }
    } else {
        (EnvValues::new(), false)
    };
    let output = capture(
        command,
        "hub onboarding script",
        Duration::from_secs(60),
        OUTPUT_LIMIT,
        None,
    )
    .await?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut text: String = stdout
        .lines()
        .take_while(|line| !line.contains("review 后提交"))
        .filter(|line| !line.contains("未写入任何 secret") && !line.contains("预热包指纹"))
        .map(|line| format!("{line}\n"))
        .collect();
    if !stderr.trim().is_empty() {
        text.push_str(&stderr);
    }
    let mut success = output.status.success() && !output.truncated && stderr.trim().is_empty();
    if success {
        if let Some(directory) = make_directory {
            let workflow = &planned_files[0];
            let generated = generate_make_settings(
                &fs::read_to_string(target.join(workflow))
                    .context("Hub did not generate a Makefile workflow template")?,
                directory,
                &toolchain.detected_apt_deps,
                toolchain.is_embedded,
            );
            text = if request.dry_run {
                format!("[dry-run] Would write {workflow}\n{generated}")
            } else {
                write_atomic(&dir.join(workflow), generated.as_bytes())
                    .context("Could not write the Makefile workflow")?;
                format!("Generated {workflow}\n")
            };
        }
    }
    if invalid_env {
        text.push_str("\nIgnored unreadable or invalid local credentials; workflows can use their existing fallback.\n");
    }
    if success && request.dry_run {
        if make_directory.is_none()
            && !toolchain.detected_apt_deps.is_empty()
            && matches!(kind, "cpp" | "rust")
        {
            text = inject_apt_packages(&text, &toolchain.detected_apt_deps);
        }
        if request.commit {
            text.push_str("\nWould commit only generated workflows and push.\n");
        }
        if !request.no_secrets && !values.is_empty() {
            text.push_str("\nWould configure repository secrets if a GitHub origin is present.\n");
        }
    } else if success {
        let workflows = detect_workflows(&dir);
        success = planned_files.iter().all(|path| {
            workflows.iter().any(|workflow| {
                Path::new(path)
                    .file_name()
                    .is_some_and(|name| name == workflow.file_name.as_str())
                    && workflow.uses_hub_v1
            })
        });
        if !success {
            text.push_str("\nOne or more expected workflows were not generated.\n");
        }
        if success
            && make_directory.is_none()
            && !toolchain.detected_apt_deps.is_empty()
            && matches!(kind, "cpp" | "rust")
        {
            let rel = if kind == "cpp" {
                ".github/workflows/hub-cpp.yml"
            } else {
                ".github/workflows/hub-rust.yml"
            };
            let path = dir.join(rel);
            let original = fs::read_to_string(&path)?;
            let updated = inject_apt_packages(&original, &toolchain.detected_apt_deps);
            if updated != original {
                write_atomic(&path, updated.as_bytes())?;
            }
        }
        if success && !request.no_secrets && !invalid_env {
            if values.is_empty() {
                text.push_str("\nNo local credentials; kept workflow cache fallback.\n");
            } else {
                configure_secrets(&dir, kind, &values, &mut text).await;
            }
        }
        if success && request.commit {
            if let Err(error) = commit_generated(&dir, &planned_files).await {
                success = false;
                text.push_str(&format!("\n{error:#}\n"));
            } else {
                text.push_str("\nCommitted workflows and pushed.\n");
            }
        } else if success {
            text.push_str("\nReview the generated workflows before committing.\n");
        }
    }
    let mut warmpack_in_r2 = None;
    if success && kind == "mc" {
        if let Some(fingerprint) = toolchain.warmpack_fingerprint {
            text.push_str(&format!("\nWarm-pack fingerprint: {fingerprint}\n"));
            if let Some(creds) = R2Credentials::from_env(&values) {
                let key = format!("pack/warmpack-{fingerprint}.tar.zst");
                warmpack_in_r2 = match client {
                    Some(client) => r2::head_with_client(client, &creds, &key).await.ok(),
                    None => r2::head_object_exists(&creds, &key).await.ok(),
                };
            }
        }
    }
    Ok(OnboardResult {
        dry_run: request.dry_run,
        success,
        detected_kind: kind.into(),
        planned_files,
        output: sanitize_env(ANSI.replace_all(text.trim(), "").as_ref(), &values),
        multi_job_advice,
        warmpack_in_r2,
    })
}

pub(crate) fn validate_request(request: &OnboardRequest) -> bool {
    let project_path = request.project_path.as_deref().unwrap_or(".");
    if !valid_project_path(project_path) {
        return false;
    }
    let kind = request
        .kind
        .as_deref()
        .unwrap_or_else(|| ecosystem_at(&request.dir.join(project_path)).tag());
    matches!(kind, "mc" | "rust" | "cpp")
        && (kind == "mc"
            || !(request.with_headless
                || request.headless_prefix.is_some()
                || request.tasks.is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn make_projects_keep_custom_jobs_and_use_the_hub_make_path() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("sample-project");
        fs::create_dir_all(path.join("gcc"))?;
        fs::write(path.join("gcc/Makefile"), "CC := arm-none-eabi-gcc\n")?;
        fs::create_dir_all(path.join(".github/workflows"))?;
        let custom = path.join(".github/workflows/pipeline.yml");
        fs::write(
            &custom,
            "jobs:\n  build:\n    runs-on: ubuntu-latest\n  sim:\n    needs: build\n",
        )?;
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let hub = if is_hub_root(&checkout) {
            checkout.canonicalize()?
        } else {
            let mock = temp.path().join("mock-hub");
            fs::create_dir_all(mock.join("tools"))?;
            fs::create_dir_all(mock.join(".github/workflows"))?;
            fs::write(mock.join(".github/workflows/reusable-build.yml"), "")?;
            fs::write(
                mock.join("tools/onboard.sh"),
                r#"set -eu
dir=''
dry=0
while (( $# )); do
    case "$1" in
        --dir) dir="$2"; shift 2 ;;
        --kind|--project-path) shift 2 ;;
        --secrets-from) [[ -d "$2" ]]; shift 2 ;;
        --no-secrets) shift ;;
        --dry-run) dry=1; shift ;;
        *) exit 2 ;;
    esac
done
if (( ! dry )); then
    mkdir -p "$dir/.github/workflows"
    cat > "$dir/.github/workflows/hub-cpp.yml" <<'YAML'
jobs:
  cpp:
    uses: dkjsiogu/dev-build-hub/.github/workflows/reusable-cpp.yml@v1
    with:
      apt-packages: ''
      cmake-args: ''
      run-ctest: true
YAML
fi
"#,
            )?;
            mock
        };
        let request = OnboardRequest {
            dir: path.clone(),
            no_secrets: true,
            dry_run: true,
            ..OnboardRequest::default()
        };
        let preview = onboard(&hub, request.clone()).await?;
        assert!(preview.success, "{}", preview.output);
        assert!(preview.multi_job_advice.is_some());
        assert!(preview
            .output
            .contains("custom-commands: 'make -C gcc -j$(nproc)'"));
        assert!(preview.output.contains("run-ctest: false"));
        assert!(preview.output.contains("use-lld: false"));
        assert!(preview
            .output
            .contains("apt-packages: 'gcc-arm-none-eabi libnewlib-arm-none-eabi make'"));
        assert!(!preview.output.contains("run-ctest: true"));
        assert!(!preview.output.contains("apt-packages: ''"));
        let workflow = path.join(".github/workflows/hub-cpp.yml");
        assert!(!workflow.exists());
        let applied = onboard(
            &hub,
            OnboardRequest {
                dry_run: false,
                ..request
            },
        )
        .await?;
        assert!(applied.success, "{}", applied.output);
        let workflow = fs::read_to_string(workflow)?;
        assert_eq!(
            preview.output.split_once('\n').unwrap().1,
            workflow.trim_end()
        );
        assert!(workflow.contains("custom-commands: 'make -C gcc -j$(nproc)'"));
        assert!(workflow.contains("run-ctest: false"));
        assert!(workflow.contains("gcc-arm-none-eabi libnewlib-arm-none-eabi"));
        assert!(fs::read_to_string(custom)?.contains("needs: build"));
        Ok(())
    }

    #[tokio::test]
    async fn nested_custom_pipeline_preview_needs_neither_project_path_nor_hub() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::create_dir(root.join(".git"))?;
        fs::create_dir_all(root.join(".github/workflows"))?;
        fs::write(
            root.join(".github/workflows/pipeline.yml"),
            "jobs:\n  build:\n    runs-on: ubuntu-latest\n  test:\n    needs: build\n",
        )?;
        fs::create_dir_all(root.join("stack/planner/src"))?;
        fs::write(
            root.join("stack/planner/src/CMakeLists.txt"),
            "project(planner)\n",
        )?;
        let request = OnboardRequest {
            dir: root.into(),
            dry_run: true,
            ..OnboardRequest::default()
        };
        let direct = onboard(&root.join("missing-hub"), request.clone()).await?;
        let mut engine = crate::StratosEngine::new(crate::model::StratosConfig::default())?;
        engine.hub_root = None;
        let result = engine.onboard(request).await?;
        assert_eq!(result.output, direct.output);
        assert!(result.success && result.dry_run);
        assert_eq!(result.detected_kind, "multi-job");
        assert!(result.planned_files.is_empty());
        assert!(result
            .multi_job_advice
            .unwrap()
            .contains("with.project-path"));
        assert!(result
            .output
            .contains("stack/planner/src → reusable-cpp.yml@v1"));
        assert!(!root.join(".github/workflows/hub-cpp.yml").exists());
        let snapshot = engine.inspect_project(root, false).await?;
        assert_eq!(snapshot.ecosystem, Ecosystem::MultiJob);
        assert!(snapshot
            .toolchain
            .summary
            .contains("nested: stack/planner/src"));
        Ok(())
    }

    #[tokio::test]
    async fn cmake_onboard_fills_detected_apt_deps_in_dry_run_and_apply() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("vision-nav");
        fs::create_dir_all(&path)?;
        fs::write(
            path.join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.16)\nproject(vision_nav)\nfind_package(Eigen3 REQUIRED)\nfind_package(OpenCV REQUIRED)\n",
        )?;
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let hub = if is_hub_root(&checkout) {
            checkout.canonicalize()?
        } else {
            let mock = temp.path().join("mock-hub");
            fs::create_dir_all(mock.join("tools"))?;
            fs::create_dir_all(mock.join(".github/workflows"))?;
            fs::write(mock.join(".github/workflows/reusable-build.yml"), "")?;
            fs::write(
                mock.join("tools/onboard.sh"),
                r#"set -eu
dir=''
dry=0
while (( $# )); do
    case "$1" in
        --dir) dir="$2"; shift 2 ;;
        --kind|--project-path) shift 2 ;;
        --secrets-from) [[ -d "$2" ]]; shift 2 ;;
        --no-secrets) shift ;;
        --dry-run) dry=1; shift ;;
        *) exit 2 ;;
    esac
done
read -r -d '' YAML <<'EOF' || true
jobs:
  cpp:
    uses: dkjsiogu/dev-build-hub/.github/workflows/reusable-cpp.yml@v1
    with:
      project-path: '.'
      apt-packages: ''
      cmake-args: ''
      run-ctest: true
EOF
if (( dry )); then
    printf '  [dry-run] Would write %s/.github/workflows/hub-cpp.yml\n' "$dir"
    printf '%s\n' "$YAML" | sed 's/^/    /'
else
    mkdir -p "$dir/.github/workflows"
    printf '%s\n' "$YAML" > "$dir/.github/workflows/hub-cpp.yml"
fi
"#,
            )?;
            mock
        };

        let request = OnboardRequest {
            dir: path.clone(),
            no_secrets: true,
            dry_run: true,
            ..OnboardRequest::default()
        };
        let preview = onboard(&hub, request.clone()).await?;
        assert!(preview.success, "{}", preview.output);
        assert!(
            preview
                .output
                .contains("apt-packages: 'libopencv-dev libeigen3-dev'"),
            "unexpected preview:\n{}",
            preview.output
        );
        assert!(!preview.output.contains("apt-packages: ''"));
        assert!(!path.join(".github/workflows/hub-cpp.yml").exists());

        let applied = onboard(
            &hub,
            OnboardRequest {
                dry_run: false,
                ..request
            },
        )
        .await?;
        assert!(applied.success, "{}", applied.output);
        let written = fs::read_to_string(path.join(".github/workflows/hub-cpp.yml"))?;
        assert!(written.contains("apt-packages: 'libopencv-dev libeigen3-dev'"));
        assert!(!written.contains("apt-packages: ''"));

        // Verify merge deduplicates existing packages cleanly
        let merged = inject_apt_packages(
            "      apt-packages: 'gcc-arm-none-eabi libeigen3-dev'\n",
            &[
                "gcc-arm-none-eabi".to_owned(),
                "libeigen3-dev".to_owned(),
                "libopencv-dev".to_owned(),
            ],
        );
        assert_eq!(
            merged,
            "      apt-packages: 'gcc-arm-none-eabi libeigen3-dev libopencv-dev'\n"
        );
        Ok(())
    }
}

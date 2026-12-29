//! Local artifact vault, durable bundle index, and bounded text previews.

use crate::{
    config, github,
    model::{
        ArtifactBundle, ArtifactFileEntry, ArtifactFileKind, ArtifactTextPreview, HeadlessReport,
    },
    secrets::{redaction_values, sanitize_env},
};
use anyhow::{bail, Context, Result};
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::HashMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

pub use crate::model::RegisterBundleMeta;

const BUNDLE_LIMIT: usize = 128;
const PER_PROJECT_PROTECT: usize = 6;
const PER_PROJECT_CAP: usize = 36;
const PREVIEW_LIMIT: usize = 1_048_576;
const JSON_PRETTY_LIMIT: usize = 512 * 1024;
const BINARY_PROBE: usize = 4096;

pub fn vault_root() -> Result<PathBuf> {
    Ok(config::cache_dir()?.join("artifacts"))
}

pub fn index_path() -> Result<PathBuf> {
    Ok(config::cache_dir()?.join("artifact-index.json"))
}

pub fn is_within_vault(path: &Path) -> bool {
    let Ok(vault) = vault_root() else {
        return false;
    };
    let Ok(abs_target) = std::path::absolute(path) else {
        return false;
    };
    let Ok(abs_vault) = std::path::absolute(&vault) else {
        return false;
    };
    if abs_target.starts_with(&abs_vault) {
        return true;
    }
    if let Ok(real_vault) = vault.canonicalize() {
        if abs_target.starts_with(&real_vault) {
            return true;
        }
        if let Ok(real_target) = path.canonicalize() {
            return real_target.starts_with(&real_vault);
        }
    }
    false
}

pub fn vault_run_dir(project_root: &Path, run_id: u64) -> Result<PathBuf> {
    Ok(run_dir(
        &vault_root()?,
        &project_root.canonicalize()?,
        run_id,
    ))
}

fn run_dir(vault: &Path, project: &Path, run_id: u64) -> PathBuf {
    let name: String = file_name(project)
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = name.trim_matches('_');
    let name = if name.is_empty() { "project" } else { name };
    // Leave room for the hash and avoid exceeding the filesystem's component length
    // when replacement underscores or a multibyte project name fill the original name.
    let name = &name[..name.floor_char_boundary(240)];
    let run = if run_id == 0 {
        format!("manual-{}", Utc::now().timestamp())
    } else {
        format!("run-{run_id}")
    };
    vault
        .join(format!("{name}-{}", path_hash(project)))
        .join(run)
}

fn path_hash(path: &Path) -> String {
    hex::encode(&Sha256::digest(path.as_os_str().as_encoded_bytes())[..4])
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

struct Index(PathBuf);

fn valid_bundle_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 160
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn to_summary(bundle: &ArtifactBundle) -> ArtifactBundle {
    let headless_summary = bundle
        .headless_report
        .as_ref()
        .map(HeadlessReport::summary)
        .or_else(|| bundle.headless_summary.clone());
    ArtifactBundle {
        id: bundle.id.clone(),
        project_name: bundle.project_name.clone(),
        project_path: bundle.project_path.clone(),
        repo_slug: bundle.repo_slug.clone(),
        workflow: bundle.workflow.clone(),
        branch: bundle.branch.clone(),
        run_id: bundle.run_id,
        run_url: bundle.run_url.clone(),
        root_dir: bundle.root_dir.clone(),
        exists: bundle.exists,
        pulled_at: bundle.pulled_at,
        source: bundle.source.clone(),
        total_files: bundle.total_files,
        total_bytes: bundle.total_bytes,
        image_count: bundle.image_count,
        report_count: bundle.report_count,
        log_count: bundle.log_count,
        binary_count: bundle.binary_count,
        files: Vec::new(),
        headless_summary,
        headless_report: None,
        cache_metric: bundle.cache_metric.clone(),
    }
}

fn is_legacy_bundle(bundle: &ArtifactBundle) -> bool {
    !bundle.files.is_empty() || bundle.headless_report.is_some()
}

fn needs_headless_check_upgrade(bundle: &ArtifactBundle) -> bool {
    bundle.headless_report.as_ref().is_some_and(|report| {
        report.scenarios.iter().any(|sc| {
            (sc.checks_total > 0 && sc.checks.is_empty())
                || (report.scenarios.len() == 1
                    && sc.screenshots.is_empty()
                    && !report.all_screenshots.is_empty())
        })
    })
}

fn apply_retention(bundles: &mut Vec<ArtifactBundle>) -> Vec<String> {
    bundles.sort_by_key(|bundle| Reverse(bundle.pulled_at));
    if bundles.len() <= BUNDLE_LIMIT {
        return Vec::new();
    }
    // Track each bundle's rank (0 = newest) inside its project so fair eviction only triggers
    // above BUNDLE_LIMIT: noisy repos (> PER_PROJECT_CAP) trim first, quiet repos keep up to
    // PER_PROJECT_PROTECT.
    let mut seen: HashMap<PathBuf, usize> = HashMap::new();
    let mut ranks: Vec<usize> = Vec::with_capacity(bundles.len());
    for bundle in bundles.iter() {
        let r = seen.entry(bundle.project_path.clone()).or_insert(0);
        ranks.push(*r);
        *r += 1;
    }
    let mut drop_flags = vec![false; bundles.len()];
    let mut remaining = bundles.len();
    for threshold in [PER_PROJECT_CAP, PER_PROJECT_PROTECT, 0] {
        for idx in (0..bundles.len()).rev() {
            if remaining <= BUNDLE_LIMIT {
                break;
            }
            if !drop_flags[idx] && ranks[idx] >= threshold {
                drop_flags[idx] = true;
                remaining -= 1;
            }
        }
    }
    let mut kept = Vec::with_capacity(remaining);
    let mut evicted = Vec::with_capacity(bundles.len() - remaining);
    for (idx, bundle) in bundles.drain(..).enumerate() {
        if drop_flags[idx] {
            evicted.push(bundle.id);
        } else {
            kept.push(bundle);
        }
    }
    *bundles = kept;
    evicted
}

impl Index {
    fn local() -> Result<Self> {
        Ok(Self(index_path()?))
    }

    fn details_dir(&self) -> PathBuf {
        self.0
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .join("artifact-details")
    }

    fn detail_path(&self, bundle_id: &str) -> Option<PathBuf> {
        valid_bundle_id(bundle_id).then(|| self.details_dir().join(format!("{bundle_id}.json")))
    }

    fn write_detail(&self, bundle: &ArtifactBundle) -> Result<()> {
        let Some(path) = self.detail_path(&bundle.id) else {
            bail!("Invalid artifact bundle id");
        };
        let mut full = bundle.clone();
        if full.headless_summary.is_none() {
            full.headless_summary = full.headless_report.as_ref().map(HeadlessReport::summary);
        }
        config::write_json_compact_atomic(&path, &full)
            .context("Could not save artifact bundle detail")
    }

    fn remove_detail(&self, bundle_id: &str) {
        if let Some(path) = self.detail_path(bundle_id) {
            let _ = fs::remove_file(path);
        }
    }

    fn read_detail(&self, bundle_id: &str) -> Option<ArtifactBundle> {
        let path = self.detail_path(bundle_id)?;
        let (file, _) = config::open_regular_file(&path).ok()?;
        let mut bytes = Vec::new();
        file.take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    fn read_raw(&self) -> Result<Vec<ArtifactBundle>> {
        match config::open_regular_file(&self.0) {
            Ok((mut file, _)) => {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)
                    .context("Could not read the artifact index")?;
                serde_json::from_slice(&bytes).context("Invalid artifact index")
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error).context("Could not read the artifact index"),
        }
    }

    fn read(&self) -> Result<Vec<ArtifactBundle>> {
        let bundles = self.read_raw()?;
        if bundles.iter().any(is_legacy_bundle) {
            self.migrate_legacy()
        } else {
            Ok(bundles)
        }
    }

    fn lock_checked(&self) -> Result<fs::File> {
        let lock_path = self.0.with_extension("lock");
        match config::symlink_free_metadata(&lock_path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => bail!("Expected a regular artifact index lock file"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("Could not inspect the artifact index lock"),
        }
        Ok(config::lock_file(&lock_path)?)
    }

    fn migrate_legacy(&self) -> Result<Vec<ArtifactBundle>> {
        let _lock = self.lock_checked()?;
        let mut bundles = self.read_raw()?;
        let mut changed = false;
        let hub = discover_hub();
        for bundle in &mut bundles {
            if !is_legacy_bundle(bundle) {
                continue;
            }
            if bundle_exists(&bundle.root_dir) && needs_headless_check_upgrade(bundle) {
                if let Some(mut upgraded) = github::inspect_headless_dir(&bundle.root_dir) {
                    let values = redaction_values(
                        [bundle.project_path.as_path(), bundle.root_dir.as_path()]
                            .into_iter()
                            .chain(hub.as_deref()),
                    );
                    scrub_headless_report(&mut upgraded, |text| sanitize_env(text, &values));
                    bundle.headless_report = Some(upgraded);
                }
            }
            if valid_bundle_id(&bundle.id) {
                self.write_detail(bundle)?;
            }
            *bundle = to_summary(bundle);
            changed = true;
        }
        if changed {
            let evicted = apply_retention(&mut bundles);
            for id in evicted {
                self.remove_detail(&id);
            }
            config::write_json_compact_atomic(&self.0, &bundles)
                .context("Could not save the migrated artifact index")?;
        }
        Ok(bundles)
    }

    fn update<T>(&self, edit: impl FnOnce(&mut Vec<ArtifactBundle>) -> (T, bool)) -> Result<T> {
        let _lock = self.lock_checked()?;
        let mut bundles = self.read_raw()?;
        let (result, changed) = edit(&mut bundles);
        if changed {
            let evicted = apply_retention(&mut bundles);
            for id in evicted {
                self.remove_detail(&id);
            }
            config::write_json_compact_atomic(&self.0, &bundles)
                .context("Could not save the artifact index")?;
        }
        Ok(result)
    }

    fn upsert(&self, mut bundle: ArtifactBundle) -> Result<ArtifactBundle> {
        bundle.headless_summary = bundle
            .headless_report
            .as_ref()
            .map(HeadlessReport::summary)
            .or_else(|| bundle.headless_summary.clone());
        let _lock = self.lock_checked()?;
        let mut bundles = self.read_raw()?;
        if let Some(previous) = bundles.iter_mut().find(|old| old.id == bundle.id) {
            bundle.workflow = bundle.workflow.or_else(|| previous.workflow.clone());
            bundle.branch = bundle.branch.or_else(|| previous.branch.clone());
            bundle.repo_slug = bundle.repo_slug.or_else(|| previous.repo_slug.clone());
            bundle.run_url = bundle.run_url.or_else(|| previous.run_url.clone());
            self.write_detail(&bundle)?;
            *previous = to_summary(&bundle);
        } else {
            self.write_detail(&bundle)?;
            bundles.push(to_summary(&bundle));
        }
        let evicted = apply_retention(&mut bundles);
        for id in evicted {
            self.remove_detail(&id);
        }
        config::write_json_compact_atomic(&self.0, &bundles)
            .context("Could not save the artifact index")?;
        Ok(bundle)
    }

    fn try_list(&self, project_filter: Option<&Path>) -> Result<Vec<ArtifactBundle>> {
        let mut bundles = self.read()?;
        if let Some(project) = project_filter {
            bundles.retain(|bundle| config::same_path(project, &bundle.project_path));
        }
        for bundle in &mut bundles {
            bundle.exists = bundle_exists(&bundle.root_dir);
        }
        Ok(bundles)
    }

    fn load_detail(&self, bundle_id: &str, hub: Option<&Path>) -> Result<Option<ArtifactBundle>> {
        if !valid_bundle_id(bundle_id) {
            return Ok(None);
        }
        let summaries = self.read()?;
        let Some(summary) = summaries.into_iter().find(|b| b.id == bundle_id) else {
            return Ok(None);
        };
        let exists = bundle_exists(&summary.root_dir);
        if let Some(mut detail) = self.read_detail(bundle_id) {
            detail.exists = exists;
            detail.workflow = summary.workflow.or(detail.workflow);
            detail.branch = summary.branch.or(detail.branch);
            detail.repo_slug = summary.repo_slug.or(detail.repo_slug);
            detail.run_url = summary.run_url.or(detail.run_url);
            detail.pulled_at = summary.pulled_at;
            detail.source = summary.source;
            if detail.headless_summary.is_none() {
                detail.headless_summary = detail
                    .headless_report
                    .as_ref()
                    .map(HeadlessReport::summary)
                    .or(summary.headless_summary);
            }
            if exists && needs_headless_check_upgrade(&detail) {
                if let Some(mut upgraded) = github::inspect_headless_dir(&detail.root_dir) {
                    let values = redaction_values(
                        [detail.project_path.as_path(), detail.root_dir.as_path()]
                            .into_iter()
                            .chain(hub),
                    );
                    scrub_headless_report(&mut upgraded, |text| sanitize_env(text, &values));
                    detail.headless_summary = Some(upgraded.summary());
                    detail.headless_report = Some(upgraded);
                    let _ = self.write_detail(&detail);
                }
            }
            return Ok(Some(detail));
        }
        // Fallback: re-scan root_dir if detail sidecar is missing.
        if exists {
            let meta = RegisterBundleMeta {
                project_path: summary.project_path.clone(),
                project_name: summary.project_name.clone(),
                repo_slug: summary.repo_slug.clone(),
                workflow: summary.workflow.clone(),
                branch: summary.branch.clone(),
                run_id: summary.run_id,
                run_url: summary.run_url.clone(),
                root_dir: summary.root_dir.clone(),
                source: summary.source.clone(),
            };
            if let Ok(mut rebuilt) = scan_bundle_dir(meta) {
                let values = redaction_values(
                    [rebuilt.project_path.as_path(), rebuilt.root_dir.as_path()]
                        .into_iter()
                        .chain(hub),
                );
                scrub_bundle(&mut rebuilt, |text| sanitize_env(text, &values));
                rebuilt.pulled_at = summary.pulled_at;
                rebuilt.headless_summary = rebuilt
                    .headless_report
                    .as_ref()
                    .map(HeadlessReport::summary);
                let _ = self.write_detail(&rebuilt);
                return Ok(Some(rebuilt));
            }
        }
        let mut fallback = summary;
        fallback.exists = exists;
        Ok(Some(fallback))
    }

    fn prune(&self) -> Result<usize> {
        let (removed, evicted) = self.update(|bundles| {
            let mut kept = Vec::with_capacity(bundles.len());
            let mut removed_ids = Vec::new();
            for bundle in bundles.drain(..) {
                let keep = match config::symlink_free_metadata(&bundle.root_dir) {
                    Ok(metadata) => metadata.is_dir(),
                    Err(error) => error.kind() != io::ErrorKind::NotFound,
                };
                if keep {
                    kept.push(bundle);
                } else {
                    removed_ids.push(bundle.id);
                }
            }
            let removed = removed_ids.len();
            *bundles = kept;
            ((removed, removed_ids), removed > 0)
        })?;
        for id in evicted {
            self.remove_detail(&id);
        }
        Ok(removed)
    }
}

fn bundle_exists(root: &Path) -> bool {
    config::symlink_free_metadata(root).is_ok_and(|metadata| metadata.is_dir())
}

pub fn try_list_bundles(project_filter: Option<&Path>) -> Result<Vec<ArtifactBundle>> {
    Index::local()?.try_list(project_filter)
}

pub fn list_bundles(project_filter: Option<&Path>) -> Vec<ArtifactBundle> {
    try_list_bundles(project_filter).unwrap_or_default()
}

pub fn load_bundle_detail(bundle_id: &str) -> Result<Option<ArtifactBundle>> {
    Index::local()?.load_detail(bundle_id, discover_hub().as_deref())
}

pub fn list_bundles_full(project_filter: Option<&Path>) -> Result<Vec<ArtifactBundle>> {
    let index = Index::local()?;
    let hub = discover_hub();
    let summaries = index.try_list(project_filter)?;
    let mut full = Vec::with_capacity(summaries.len());
    for summary in summaries {
        match index.load_detail(&summary.id, hub.as_deref())? {
            Some(detail) => full.push(detail),
            None => full.push(summary),
        }
    }
    Ok(full)
}

pub fn latest_bundle_summary_for_project(project: &Path) -> Option<ArtifactBundle> {
    list_bundles(Some(project)).into_iter().next()
}

pub fn latest_bundle_for_project(project: &Path) -> Option<ArtifactBundle> {
    let summary = latest_bundle_summary_for_project(project)?;
    load_bundle_detail(&summary.id).ok().flatten().or(Some(summary))
}

pub(crate) fn find_bundle_for_run(project: &Path, run_id: u64) -> Option<ArtifactBundle> {
    let summary = try_list_bundles(Some(project))
        .ok()?
        .into_iter()
        .find(|b| b.run_id == run_id)?;
    load_bundle_detail(&summary.id).ok().flatten().or(Some(summary))
}

pub fn prune_missing_bundles() -> Result<usize> {
    Index::local()?.prune()
}

pub fn register_bundle(meta: RegisterBundleMeta) -> Result<ArtifactBundle> {
    register_with_hub(meta, discover_hub().as_deref())
}

pub(crate) fn register_with_hub(
    meta: RegisterBundleMeta,
    hub: Option<&Path>,
) -> Result<ArtifactBundle> {
    let mut bundle = scan_bundle_dir(meta)?;
    let values = redaction_values(
        [bundle.project_path.as_path(), bundle.root_dir.as_path()]
            .into_iter()
            .chain(hub),
    );
    let scrub = |text: &str| sanitize_env(text, &values);
    scrub_bundle(&mut bundle, scrub);
    Index::local()?.upsert(bundle)
}

fn discover_hub() -> Option<PathBuf> {
    config::discover_hub_root(&config::load_config().unwrap_or_default())
}

fn scan_bundle_dir(meta: RegisterBundleMeta) -> Result<ArtifactBundle> {
    let project_path = meta
        .project_path
        .canonicalize()
        .context("Could not open the project directory")?;
    if !project_path.is_dir() || !checked_directory(&meta.root_dir)? {
        bail!("Artifact registration requires a project directory and an artifact directory");
    }
    let root_dir = meta.root_dir.canonicalize()?;
    let project_hash = path_hash(&project_path);
    let id = if meta.run_id > 0 {
        format!("{project_hash}-run-{}", meta.run_id)
    } else {
        format!("{project_hash}-dir-{}", path_hash(&root_dir))
    };
    let mut bundle = ArtifactBundle {
        id,
        project_name: if meta.project_name.is_empty() {
            file_name(&project_path)
        } else {
            meta.project_name
        },
        project_path,
        repo_slug: meta.repo_slug,
        workflow: meta.workflow,
        branch: meta.branch,
        run_id: meta.run_id,
        run_url: meta.run_url,
        root_dir,
        exists: true,
        pulled_at: Utc::now(),
        source: if meta.source.is_empty() {
            "register".into()
        } else {
            meta.source
        },
        ..ArtifactBundle::default()
    };
    let mut pending = vec![bundle.root_dir.clone()];
    while let Some(dir) = pending.pop() {
        if !config::symlink_free_under(&bundle.root_dir, &dir)
            .context("Could not inspect artifact directory")?
            .is_dir()
        {
            continue;
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                let metadata = fs::symlink_metadata(&path)?;
                if !metadata.is_file() {
                    continue;
                }
                let kind = classify(&path, &metadata);
                match kind {
                    ArtifactFileKind::Image => bundle.image_count += 1,
                    ArtifactFileKind::ReportJson => bundle.report_count += 1,
                    ArtifactFileKind::Text | ArtifactFileKind::Log => bundle.log_count += 1,
                    ArtifactFileKind::ModJar
                    | ArtifactFileKind::Firmware
                    | ArtifactFileKind::Binary
                    | ArtifactFileKind::Archive => bundle.binary_count += 1,
                    ArtifactFileKind::Other => {}
                }
                let rel_path = path
                    .strip_prefix(&bundle.root_dir)?
                    .iter()
                    .map(|part| part.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                bundle.total_bytes = bundle.total_bytes.saturating_add(metadata.len());
                bundle.files.push(ArtifactFileEntry {
                    name: file_name(&path),
                    path,
                    rel_path,
                    kind,
                    size_bytes: metadata.len(),
                    modified_at: metadata.modified().ok().map(Into::into),
                });
            }
        }
    }
    bundle.files.sort_unstable_by(|left, right| {
        (left.kind, &left.rel_path).cmp(&(right.kind, &right.rel_path))
    });
    bundle.total_files = bundle.files.len();
    bundle.headless_report = github::inspect_headless_dir(&bundle.root_dir);
    bundle.headless_summary = bundle.headless_report.as_ref().map(HeadlessReport::summary);
    let mut paths: Vec<_> = bundle.files.iter().map(|file| file.path.clone()).collect();
    paths.sort_unstable();
    bundle.cache_metric = github::extract_downloaded_cache_metric(&paths);
    Ok(bundle)
}

fn checked_directory(path: &Path) -> Result<bool> {
    Ok(config::symlink_free_metadata(path)
        .context("Could not inspect artifact directory")?
        .is_dir())
}

fn classify(path: &Path, metadata: &fs::Metadata) -> ArtifactFileKind {
    use ArtifactFileKind::*;
    let extension = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" => Image,
        "json" => ReportJson,
        "log" => Log,
        "md" | "txt" | "csv" | "tsv" | "toml" | "yml" | "yaml" | "xml" | "map" | "cfg" | "ini"
        | "properties" => Text,
        "jar" => ModJar,
        "elf" | "bin" | "hex" | "uf2" => Firmware,
        "zip" | "tar" | "gz" | "zst" | "xz" | "7z" | "tgz" => Archive,
        "so" | "dll" | "dylib" | "exe" => Binary,
        _ if is_executable(metadata) => Binary,
        _ => Other,
    }
}

fn is_executable(_metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        _metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    false
}

fn scrub_bundle(bundle: &mut ArtifactBundle, scrub: impl Fn(&str) -> String) {
    let scrub_path = |path: &mut PathBuf| *path = scrub(&path.to_string_lossy()).into();
    bundle.project_name = scrub(&bundle.project_name);
    bundle.source = scrub(&bundle.source);
    scrub_path(&mut bundle.project_path);
    scrub_path(&mut bundle.root_dir);
    for text in [
        &mut bundle.workflow,
        &mut bundle.branch,
        &mut bundle.repo_slug,
        &mut bundle.run_url,
    ]
    .into_iter()
    .flatten()
    {
        *text = scrub(text);
    }
    for file in &mut bundle.files {
        scrub_path(&mut file.path);
        file.name = scrub(&file.name);
        file.rel_path = scrub(&file.rel_path);
    }
    if let Some(metric) = &mut bundle.cache_metric {
        metric.summary_label = scrub(&metric.summary_label);
    }
    if let Some(report) = &mut bundle.headless_report {
        scrub_headless_report(report, scrub);
    }
}

fn scrub_headless_report(
    report: &mut crate::model::HeadlessReport,
    scrub: impl Fn(&str) -> String,
) {
    let scrub_path = |path: &mut PathBuf| *path = scrub(&path.to_string_lossy()).into();
    scrub_path(&mut report.raw_dir);
    for path in report
        .summary_json_path
        .iter_mut()
        .chain(&mut report.all_screenshots)
    {
        scrub_path(path);
    }
    for verdict in &mut report.scenarios {
        verdict.name = scrub(&verdict.name);
        verdict.status = scrub(&verdict.status);
        for check in &mut verdict.checks {
            check.name = scrub(&check.name);
            check.detail = scrub(&check.detail);
        }
        for check in &mut verdict.failed_checks {
            *check = scrub(check);
        }
        for path in verdict.json_path.iter_mut().chain(&mut verdict.screenshots) {
            scrub_path(path);
        }
    }
}

pub fn read_text_preview(path: &Path, max_bytes: usize) -> Result<ArtifactTextPreview> {
    read_preview_with_hub(path, max_bytes, discover_hub().as_deref())
}

pub(crate) fn read_preview_with_hub(
    path: &Path,
    max_bytes: usize,
    hub: Option<&Path>,
) -> Result<ArtifactTextPreview> {
    let name = file_name(path);
    if name == ".env" || name.starts_with(".env.") {
        bail!("Credential files cannot be previewed");
    }
    let (file, metadata) =
        config::open_regular_file(path).context("Could not open artifact file")?;
    let path = path.canonicalize()?;
    let kind = classify(&path, &metadata);
    if !kind.is_text_readable() && kind != ArtifactFileKind::Other {
        bail!("Artifact is not a text file ({kind})");
    }
    let cap = max_bytes.clamp(1024, PREVIEW_LIMIT);
    let mut bytes = Vec::new();
    file.take((cap + 1).max(BINARY_PROBE) as u64)
        .read_to_end(&mut bytes)?;
    if bytes[..bytes.len().min(BINARY_PROBE)].contains(&0)
        && (!kind.is_text_readable() || std::str::from_utf8(&bytes).is_err())
    {
        bail!("Artifact appears to be binary");
    }
    let projects = Index::local()
        .and_then(|index| index.read())
        .unwrap_or_default()
        .into_iter()
        .filter(|bundle| path.starts_with(&bundle.root_dir))
        .map(|bundle| bundle.project_path)
        .collect::<Vec<_>>();
    let values = redaction_values(
        path.ancestors()
            .skip(1)
            .chain(projects.iter().map(PathBuf::as_path))
            .chain(hub),
    );
    let scrub = |text: &str| sanitize_env(text, &values);
    let mut truncated = bytes.len() > cap;
    let pretty =
        if kind == ArtifactFileKind::ReportJson && !truncated && bytes.len() <= JSON_PRETTY_LIMIT {
            serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|value| serde_json::to_string_pretty(&value).ok())
                .map(|pretty| scrub(&pretty))
                .filter(|pretty| pretty.len() <= cap)
        } else {
            None
        };
    let is_pretty_json = pretty.is_some();
    let mut content = pretty.unwrap_or_else(|| scrub(&String::from_utf8_lossy(&bytes)));
    if content.len() > cap {
        content.truncate(content.floor_char_boundary(cap));
        truncated = true;
    }
    Ok(ArtifactTextPreview {
        path: scrub(&path.to_string_lossy()).into(),
        name: scrub(&name),
        kind,
        line_count: content.lines().count(),
        content,
        total_bytes: metadata.len(),
        truncated,
        is_pretty_json,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::SecretValue;

    #[test]
    fn classifies_and_counts_files_in_display_order() -> Result<()> {
        use ArtifactFileKind::*;
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::create_dir(root.join("nested"))?;
        for name in [
            "nested/capture.PNG",
            "cover.gif",
            "hub-headless-summary.json",
            "hub-cpp-stats.json",
            "validation.json",
            "mod.jar",
            "board.elf",
            "board.bin",
            "board.hex",
            "board.uf2",
            "plugin.so",
            "bundle.tar.zst",
            "hub-cpp.log",
            "readme.md",
            "unknown.data",
        ] {
            fs::write(root.join(name), "")?;
        }
        fs::write(
            root.join("hub-cpp-stats.json"),
            r#"{"sccacheMode":"r2","cacheHits":8,"cacheMisses":2}"#,
        )?;
        fs::write(
            root.join("hub-headless-summary.json"),
            r#"{"result":"PASS","scenarios":[{"scenario":"render","status":"PASS","checks":"1/1"}]}"#,
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt};
            let executable = root.join("tool");
            fs::write(&executable, "")?;
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))?;
            fs::set_permissions(root.join("readme.md"), fs::Permissions::from_mode(0o755))?;
            symlink(root.join("nested"), root.join("linked-dir"))?;
            symlink(
                root.join("hub-cpp-stats.json"),
                root.join("linked-stats.json"),
            )?;
            assert!(scan_bundle_dir(RegisterBundleMeta {
                project_path: root.into(),
                root_dir: root.join("linked-dir"),
                ..RegisterBundleMeta::default()
            })
            .is_err());
        }
        let bundle = scan_bundle_dir(RegisterBundleMeta {
            project_path: root.into(),
            root_dir: root.into(),
            ..RegisterBundleMeta::default()
        })?;
        let files: Vec<_> = bundle
            .files
            .iter()
            .map(|file| (file.kind, file.rel_path.as_str()))
            .collect();
        let mut expected = vec![
            (Image, "cover.gif"),
            (Image, "nested/capture.PNG"),
            (ReportJson, "hub-cpp-stats.json"),
            (ReportJson, "hub-headless-summary.json"),
            (ReportJson, "validation.json"),
            (ModJar, "mod.jar"),
            (Firmware, "board.bin"),
            (Firmware, "board.elf"),
            (Firmware, "board.hex"),
            (Firmware, "board.uf2"),
            (Binary, "plugin.so"),
            (Archive, "bundle.tar.zst"),
            (Log, "hub-cpp.log"),
            (Text, "readme.md"),
            (Other, "unknown.data"),
        ];
        if cfg!(unix) {
            expected.insert(11, (Binary, "tool"));
        }
        assert_eq!(files, expected);
        assert_eq!(bundle.total_files, expected.len());
        assert_eq!(
            bundle.total_bytes,
            bundle.files.iter().map(|file| file.size_bytes).sum::<u64>()
        );
        assert_eq!(
            (bundle.image_count, bundle.report_count, bundle.log_count),
            (2, 3, 2)
        );
        assert_eq!(bundle.binary_count, 7 + usize::from(cfg!(unix)));
        assert!(bundle.files.iter().all(|file| file.modified_at.is_some()));
        assert_eq!(bundle.cache_metric.unwrap().hits, 8);
        assert!(bundle.headless_report.unwrap().overall_pass);
        Ok(())
    }

    #[test]
    fn persists_upserts_caps_and_prunes_without_removing_artifacts() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let index_path = temp.path().join("artifact-index.json");
        let index = Index(index_path.clone());
        let project = temp.path().join("project");
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        for dir in [&project, &first, &second] {
            fs::create_dir(dir)?;
        }
        fs::write(first.join("keep.txt"), "first")?;
        fs::write(second.join("keep.txt"), "second")?;
        let run = |root_dir: &Path| RegisterBundleMeta {
            project_path: project.clone(),
            run_id: 42,
            root_dir: root_dir.into(),
            ..RegisterBundleMeta::default()
        };
        let old = index.upsert(scan_bundle_dir(RegisterBundleMeta {
            workflow: Some("example.yml".into()),
            branch: Some("main".into()),
            repo_slug: Some("example/fixture".into()),
            run_url: Some("https://github.com/example/fixture/actions/runs/42".into()),
            ..run(&first)
        })?)?;
        let updated = index.upsert(scan_bundle_dir(run(&second))?)?;
        assert_eq!(updated.id, old.id);
        assert_eq!(updated.root_dir, second.canonicalize()?);
        assert_eq!(updated.workflow, old.workflow);
        assert_eq!(updated.branch, old.branch);
        assert_eq!(updated.repo_slug, old.repo_slug);
        assert_eq!(updated.run_url, old.run_url);
        assert_eq!(updated.total_bytes, 6);
        assert_eq!(Index(index_path.clone()).try_list(Some(&project))?.len(), 1);
        // Index stores compact summaries with files stripped while sidecar stores full detail.
        let summary_index = Index(index_path.clone()).try_list(Some(&project))?;
        assert!(summary_index[0].files.is_empty());
        let detail = Index(index_path.clone())
            .load_detail(&old.id, None)?
            .unwrap();
        assert_eq!(detail.files.len(), 1);

        let manual = |dir: &Path| {
            scan_bundle_dir(RegisterBundleMeta {
                run_id: 0,
                ..run(dir)
            })
        };
        let manual_id = manual(&first)?.id;
        assert_eq!(manual(&first)?.id, manual_id);
        assert_ne!(manual(&second)?.id, manual_id);

        // Fair per-project retention: one noisy repo with 50 bundles must not evict quiet repo's bundles.
        let noisy = temp.path().join("noisy");
        let quiet = temp.path().join("quiet");
        fs::create_dir(&noisy)?;
        fs::create_dir(&quiet)?;
        let base_time = updated.pulled_at;
        index.upsert(ArtifactBundle {
            id: "quiet-1".into(),
            project_path: quiet.clone(),
            root_dir: first.clone(),
            pulled_at: base_time,
            ..ArtifactBundle::default()
        })?;
        for n in 1..=50 {
            index.upsert(ArtifactBundle {
                id: format!("noisy-{n}"),
                project_path: noisy.clone(),
                root_dir: first.clone(),
                pulled_at: base_time + chrono::TimeDelta::seconds(n as i64),
                ..ArtifactBundle::default()
            })?;
        }
        let noisy_kept = index.try_list(Some(&noisy))?;
        assert_eq!(noisy_kept.len(), 50);
        assert_eq!(index.try_list(Some(&quiet))?.len(), 1);

        // Across many projects hitting BUNDLE_LIMIT, noisy repos trim first and quiet repos retain protected bundles.
        for proj_idx in 0..10 {
            let p = temp.path().join(format!("p-{proj_idx}"));
            fs::create_dir_all(&p)?;
            for run_idx in 0..20 {
                index.upsert(ArtifactBundle {
                    id: format!("p{proj_idx}-{run_idx}"),
                    project_path: p.clone(),
                    root_dir: first.clone(),
                    pulled_at: base_time + chrono::TimeDelta::seconds(1000 + (proj_idx * 20 + run_idx) as i64),
                    ..ArtifactBundle::default()
                })?;
            }
        }
        let all = index.try_list(None)?;
        assert_eq!(all.len(), BUNDLE_LIMIT);
        assert!(!index.details_dir().join("noisy-1.json").exists());
        assert!(index.try_list(Some(&noisy))?.len() <= PER_PROJECT_CAP);
        assert_eq!(index.try_list(Some(&quiet))?.len(), 1);

        let missing = temp.path().join("missing");
        fs::create_dir(&missing)?;
        index.upsert(ArtifactBundle {
            id: "missing".into(),
            root_dir: missing.clone(),
            exists: true,
            pulled_at: Utc::now() + chrono::TimeDelta::hours(1),
            ..ArtifactBundle::default()
        })?;
        fs::remove_dir(missing)?;
        let before = fs::read(&index_path)?;
        assert!(!index.try_list(None)?[0].exists);
        assert_eq!(fs::read(&index_path)?, before);
        assert_eq!(index.prune()?, 1);
        assert!(!index.details_dir().join("missing.json").exists());
        assert_eq!(index.prune()?, 0);
        assert_eq!(fs::read_to_string(first.join("keep.txt"))?, "first");
        assert_eq!(fs::read_to_string(second.join("keep.txt"))?, "second");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [&index_path, &index_path.with_extension("lock")] {
                assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
            }
        }
        Ok(())
    }

    #[test]
    fn vault_paths_preserve_unicode_and_distinguish_same_named_projects() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let a = temp.path().join("a/工程 Kit+1");
        let b = temp.path().join("b/工程 Kit+1");
        fs::create_dir_all(&a)?;
        fs::create_dir_all(&b)?;
        let path = vault_run_dir(&a, 7)?;
        assert_eq!(vault_run_dir(&a.join("."), 7)?, path);
        assert_ne!(vault_run_dir(&b, 7)?, path);
        assert_eq!(path.file_name().unwrap(), "run-7");
        let component = path
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        let (name, hash) = component.rsplit_once('-').unwrap();
        assert_eq!(name, "工程_Kit_1");
        assert_eq!(hash.len(), 8);
        assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(vault_run_dir(&a, 0)?
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("manual-"));
        let punctuation = temp.path().join("???");
        fs::create_dir(&punctuation)?;
        assert!(vault_run_dir(&punctuation, 0)?
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("project-"));
        Ok(())
    }

    #[test]
    fn text_previews_are_readable_bounded_and_redacted() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::write(
            root.join(".env.local"),
            "CACHE_TOKEN=fixture-preview-token\n",
        )?;
        let json = root.join("report.json");
        fs::write(
            &json,
            r#"{"result":"PASS","message":"fixture-preview-token"}"#,
        )?;
        let preview = read_text_preview(&json, 1024)?;
        assert!(preview.is_pretty_json);
        assert!(!preview.truncated);
        assert_eq!(preview.line_count, 4);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&preview.content)?["message"],
            "[REDACTED]"
        );

        let text = root.join("console.log");
        fs::write(
            &text,
            format!("{}fixture-preview-token\n", "a".repeat(1018)),
        )?;
        let preview = read_text_preview(&text, 1)?;
        assert!(preview.truncated);
        assert!(preview.content.len() <= 1024);
        assert!(!preview.content.contains("fixture"));
        assert_eq!(preview.total_bytes, fs::metadata(&text)?.len());

        let binary = root.join("unknown");
        let mut bytes = vec![b'a'; 2000];
        bytes.push(0);
        fs::write(&binary, bytes)?;
        assert!(read_text_preview(&binary, 1024)
            .unwrap_err()
            .to_string()
            .contains("binary"));
        assert!(read_text_preview(root, 1024).is_err());
        assert!(read_text_preview(&root.join(".env.local"), 1024).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link = root.join("link.json");
            symlink(json, &link)?;
            assert!(
                format!("{:#}", read_text_preview(&link, 1024).unwrap_err()).contains("Symlinks")
            );
            let linked_dir = root.join("linked");
            symlink(root, &linked_dir)?;
            assert!(read_text_preview(&linked_dir.join("report.json"), 1024).is_err());
        }
        Ok(())
    }

    #[test]
    fn scrubbed_index_entries_never_persist_headless_secrets() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let files = root.join("files");
        fs::create_dir(&files)?;
        fs::write(
            files.join("hub-headless-summary.json"),
            r#"{"result":"FAIL","scenarios":[{"scenario":"render","status":"fixture-report-token","detail":"failed with fixture-report-token"}]}"#,
        )?;
        let mut bundle = scan_bundle_dir(RegisterBundleMeta {
            project_path: root.into(),
            workflow: Some("workflow-fixture-report-token".into()),
            root_dir: files,
            ..RegisterBundleMeta::default()
        })?;
        let values = [("GH_TOKEN".into(), SecretValue::new("fixture-report-token"))]
            .into_iter()
            .collect();
        scrub_bundle(&mut bundle, |text| sanitize_env(text, &values));
        let index = Index(root.join("artifact-index.json"));
        let saved = index.upsert(bundle)?;
        let stored_index = fs::read_to_string(&index.0)?;
        assert!(!stored_index.contains("fixture-report-token"));
        assert!(!stored_index.contains('\n'));
        assert!(stored_index.contains("\"headless_summary\""));
        let detail_path = index.detail_path(&saved.id).unwrap();
        let stored_detail = fs::read_to_string(&detail_path)?;
        assert!(!stored_detail.contains("fixture-report-token"));
        assert!(stored_detail.contains("failed with [REDACTED]"));
        let parsed: ArtifactBundle = serde_json::from_str(&stored_detail)?;
        assert_eq!(
            parsed.headless_report.unwrap().scenarios[0].status,
            "[REDACTED]"
        );
        Ok(())
    }

    #[test]
    fn migrates_legacy_monolithic_index_once_into_compact_index_and_sidecars() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let files = root.join("files");
        fs::create_dir(&files)?;
        fs::write(
            files.join("hub-headless-summary.json"),
            r#"{"result":"PASS","scenarios":[{"scenario":"render","status":"PASS","checks":"1/1"}]}"#,
        )?;
        let mut legacy = scan_bundle_dir(RegisterBundleMeta {
            project_path: root.into(),
            root_dir: files,
            run_id: 99,
            ..RegisterBundleMeta::default()
        })?;
        // Simulate a legacy monolithic entry with pretty-printed inline files + headless_report.
        legacy.headless_summary = None;
        let index_path = root.join("artifact-index.json");
        config::write_json_atomic(&index_path, &vec![legacy.clone()])?;
        let index = Index(index_path.clone());
        let summaries = index.try_list(None)?;
        assert_eq!(summaries.len(), 1);
        assert!(summaries[0].files.is_empty());
        assert!(summaries[0].headless_report.is_none());
        assert!(summaries[0].headless_summary.as_ref().unwrap().overall_pass);
        assert!(index.detail_path(&legacy.id).unwrap().is_file());
        let compact = fs::read_to_string(&index_path)?;
        assert!(!compact.contains('\n'));
        let detail = index.load_detail(&legacy.id, None)?.unwrap();
        assert_eq!(detail.files.len(), 1);
        assert!(detail.headless_report.unwrap().overall_pass);
        Ok(())
    }
}

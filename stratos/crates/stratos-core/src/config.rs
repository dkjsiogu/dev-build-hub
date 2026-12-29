//! XDG configuration, atomic persistence, and local project pool discovery.

use crate::model::{PoolEntry, StratosConfig};
use anyhow::{anyhow, bail, Context, Result};
use directories::ProjectDirs;
use serde::Serialize;
use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

fn project_dirs() -> Result<ProjectDirs> {
    ProjectDirs::from("io", "stratos", "stratos")
        .ok_or_else(|| anyhow!("Could not locate the Stratos configuration directories"))
}

pub fn config_path() -> Result<PathBuf> {
    Ok(project_dirs()?.config_dir().join("config.json"))
}

pub fn cache_dir() -> Result<PathBuf> {
    Ok(project_dirs()?.cache_dir().to_path_buf())
}

pub fn default_env_path() -> Option<PathBuf> {
    Some(project_dirs().ok()?.config_dir().join(".env.local"))
}

/// Inspect `target` below a trusted `anchor_dir` without accepting symlinks inside the anchor.
/// System ancestors above `anchor_dir` (e.g. `/home -> /var/home` or `~/.cache`) are permitted.
pub(crate) fn symlink_free_under(anchor_dir: &Path, target: &Path) -> io::Result<fs::Metadata> {
    let anchor_abs = std::path::absolute(anchor_dir)?;
    let anchor_real = anchor_dir.canonicalize()?;
    let target_abs = std::path::absolute(target)?;
    let rel = target_abs
        .strip_prefix(&anchor_abs)
        .or_else(|_| target_abs.strip_prefix(&anchor_real))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "Path is outside anchor"))?;
    let mut current = anchor_real;
    for component in rel.components() {
        match component {
            std::path::Component::CurDir => continue,
            std::path::Component::Normal(part) => {
                current.push(part);
                reject_symlink(&current)?;
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Path escapes anchor",
                ));
            }
        }
    }
    reject_symlink(&current)
}

/// Inspect a path without accepting symlinks in user-controlled components.
/// Matches trusted system/XDG anchors so symlinked OS ancestors like `/home -> /var/home`
/// or `~/.cache` do not cause false failures.
pub(crate) fn symlink_free_metadata(path: &Path) -> io::Result<fs::Metadata> {
    let abs = std::path::absolute(path)?;
    let mut anchors: Vec<PathBuf> = Vec::with_capacity(4);
    if let Ok(dirs) = project_dirs() {
        anchors.push(dirs.cache_dir().to_path_buf());
        anchors.push(dirs.config_dir().to_path_buf());
    }
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        anchors.push(PathBuf::from(home));
    }
    anchors.push(env::temp_dir());
    // Longest prefix wins so `~/.cache/stratos/...` anchors at cache_dir rather than HOME.
    anchors.sort_by_key(|anchor| std::cmp::Reverse(anchor.as_os_str().len()));
    for anchor in anchors {
        if !anchor.exists() {
            continue;
        }
        let anchor_abs = match std::path::absolute(&anchor) {
            Ok(p) => p,
            Err(_) => continue,
        };
        let matches_raw = abs.starts_with(&anchor_abs);
        let matches_real = if !matches_raw {
            anchor
                .canonicalize()
                .ok()
                .is_some_and(|real| abs.starts_with(&real))
        } else {
            false
        };
        if matches_raw || matches_real {
            return symlink_free_under(&anchor, &abs);
        }
    }
    let ancestors: Vec<_> = abs.ancestors().skip(1).collect();
    for component in ancestors.into_iter().rev() {
        reject_symlink(component)?;
    }
    reject_symlink(&abs)
}

fn reject_symlink(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Symlinks are not allowed",
        ));
    }
    Ok(metadata)
}

pub(crate) fn open_regular_file(path: &Path) -> io::Result<(fs::File, fs::Metadata)> {
    let before = symlink_free_metadata(path)?;
    if before.is_file() {
        let file = fs::File::open(path)?;
        let metadata = file.metadata()?;
        let current = symlink_free_metadata(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let identity = |metadata: &fs::Metadata| (metadata.dev(), metadata.ino());
            if identity(&metadata) != identity(&before) && identity(&metadata) != identity(&current)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "File changed while opening",
                ));
            }
        }
        if metadata.is_file() && current.is_file() {
            return Ok((file, metadata));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "Expected a regular file",
    ))
}

pub fn load_config() -> Result<StratosConfig> {
    load_config_at(&config_path()?)
}

fn load_config_at(path: &Path) -> Result<StratosConfig> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("Invalid configuration at {}", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(StratosConfig::default()),
        Err(error) => Err(error).with_context(|| format!("Could not read {}", path.display())),
    }
}

pub fn save_config(config: &StratosConfig) -> Result<()> {
    let path = config_path()?;
    let _lock = lock_file(&path.with_extension("lock"))?;
    save_config_at(&path, config)
}

fn save_config_at(path: &Path, config: &StratosConfig) -> Result<()> {
    write_json_atomic(path, config).with_context(|| format!("Could not save {}", path.display()))
}

pub(crate) fn edit_config_at(
    path: &Path,
    edit: impl FnOnce(&mut StratosConfig) -> Result<bool>,
) -> Result<()> {
    let _lock = lock_file(&path.with_extension("lock"))?;
    let mut config = load_config_at(path)?;
    if edit(&mut config)? {
        save_config_at(path, &config)?;
    }
    Ok(())
}

pub(crate) fn lock_file(path: &Path) -> io::Result<fs::File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    file.lock()?;
    Ok(file)
}

pub(crate) fn write_json_atomic(path: &Path, data: &impl Serialize) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(data)?;
    bytes.push(b'\n');
    write_atomic(path, &bytes)?;
    Ok(())
}

pub(crate) fn write_json_compact_atomic(path: &Path, data: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(data)?;
    write_atomic(path, &bytes)?;
    Ok(())
}

pub(crate) fn write_json_atomic_fast(path: &Path, data: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(data)?;
    write_atomic_fast(path, &bytes)?;
    Ok(())
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_inner(path, bytes, true)
}

pub(crate) fn write_atomic_fast(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_inner(path, bytes, false)
}

fn write_atomic_inner(path: &Path, bytes: &[u8], sync: bool) -> io::Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let (temp_path, mut file) = loop {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp_path = parent.join(format!(".stratos-{}-{sequence}.tmp", std::process::id()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&temp_path) {
            Ok(file) => break (temp_path, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let result = (|| {
        file.write_all(bytes)?;
        if sync {
            file.sync_all()?;
        }
        drop(file);
        fs::rename(&temp_path, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp_path);
    }
    result
}

pub fn is_hub_root(path: &Path) -> bool {
    path.join("tools/onboard.sh").is_file()
        && path.join(".github/workflows/reusable-build.yml").is_file()
}

pub fn discover_hub_root(config: &StratosConfig) -> Option<PathBuf> {
    let from_ancestors = |path: PathBuf| {
        path.ancestors()
            .find(|dir| is_hub_root(dir))
            .map(Path::to_path_buf)
    };
    env::var_os("STRATOS_HUB_ROOT")
        .map(PathBuf::from)
        .filter(|path| is_hub_root(path))
        .or_else(|| config.hub_root.clone().filter(|path| is_hub_root(path)))
        .or_else(|| env::current_exe().ok().and_then(from_ancestors))
        .or_else(|| env::current_dir().ok().and_then(from_ancestors))
        .and_then(|path| path.canonicalize().ok())
}

/// Add a canonical project path. A supplied label updates an existing entry.
pub fn add_project(config: &mut StratosConfig, path: &Path, label: Option<String>) -> Result<bool> {
    let path = path
        .canonicalize()
        .with_context(|| format!("Not accessible: {}", path.display()))?;
    if !path.is_dir() {
        bail!("Not a project directory: {}", path.display());
    }
    if let Some(existing) = config
        .projects
        .iter_mut()
        .find(|entry| same_path(&entry.path, &path))
    {
        if label.is_some() {
            existing.label = label;
        }
        return Ok(false);
    }
    config
        .ignored_projects
        .retain(|ignored| !same_path(ignored, &path));
    config.projects.push(PoolEntry {
        path,
        label,
        ..PoolEntry::default()
    });
    Ok(true)
}

pub fn ignore_project(config: &mut StratosConfig, path: &Path) {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !config
        .ignored_projects
        .iter()
        .any(|p| same_path(p, &canonical))
    {
        config.ignored_projects.push(canonical);
    }
}

/// Re-scans all remembered workspace roots and quietly registers newly created repositories,
/// skipping any paths the user explicitly removed.
pub fn sync_scan_roots(config: &mut StratosConfig, max_depth: usize) -> usize {
    let roots = config.scan_roots.clone();
    let mut added = 0usize;
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        if let Ok(found) = scan_directory(&root, max_depth) {
            for dir in found {
                if config.ignored_projects.iter().any(|ig| same_path(ig, &dir)) {
                    continue;
                }
                if add_project(config, &dir, None).unwrap_or(false) {
                    added += 1;
                }
            }
        }
    }
    added
}

pub fn remove_project(config: &mut StratosConfig, path: &Path) -> bool {
    let path = path.canonicalize().or_else(|_| std::path::absolute(path));
    let Ok(path) = path else { return false };
    let previous = config.projects.len();
    config
        .projects
        .retain(|entry| !same_path(&entry.path, &path));
    previous != config.projects.len()
}

pub fn same_path(left: &Path, right: &Path) -> bool {
    left == right || left.canonicalize().is_ok_and(|path| path == right)
}

pub fn is_project_dir(path: &Path) -> bool {
    is_git_root(path) || has_build_marker(path)
}

pub(crate) fn is_git_root(path: &Path) -> bool {
    let marker = path.join(".git");
    marker.is_file() || marker.join("HEAD").is_file()
}

pub(crate) fn has_build_marker(path: &Path) -> bool {
    [
        "Cargo.toml",
        "gradlew",
        "CMakeLists.txt",
        "Makefile",
        "gcc/Makefile",
    ]
    .iter()
    .any(|marker| path.join(marker).is_file())
}

/// Return canonical project paths in stable order, without following directory symlinks.
pub fn scan_directory(root: &Path, max_depth: usize) -> Result<Vec<PathBuf>> {
    let root = root.canonicalize()?;
    if !root.is_dir() {
        bail!("Not a scan directory: {}", root.display());
    }
    let mut projects = BTreeSet::new();
    let mut pending = vec![(root, 0)];
    while let Some((dir, depth)) = pending.pop() {
        if is_project_dir(&dir) {
            projects.insert(dir.clone());
        }
        if depth >= max_depth {
            continue;
        }
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if depth == 0 => return Err(error.into()),
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with('.')
                && !matches!(name.as_ref(), "target" | "node_modules" | "build")
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                pending.push((entry.path(), depth + 1));
            }
        }
    }
    Ok(projects.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_adds_deduplicates_and_removes_projects() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        for dir in [
            "rust",
            "nested/mod",
            "target/nope",
            ".hidden",
            "build/nope",
            "node_modules/nope",
        ] {
            fs::create_dir_all(root.join(dir))?;
            fs::write(root.join(dir).join("Cargo.toml"), "")?;
        }
        let rust = root.join("rust").canonicalize()?;
        let minecraft = root.join("nested/mod").canonicalize()?;
        let mut config = StratosConfig::default();
        assert_eq!(scan_directory(root, 1)?, std::slice::from_ref(&rust));
        assert_eq!(scan_directory(root, 2)?, [minecraft, rust.clone()]);
        assert!(add_project(&mut config, &rust, None)?);
        assert!(!add_project(
            &mut config,
            &rust.join("."),
            Some("Label".into())
        )?);
        assert_eq!(config.projects[0].label.as_deref(), Some("Label"));
        fs::remove_dir_all(&rust)?;
        assert!(remove_project(&mut config, &rust));
        assert!(!remove_project(&mut config, &rust));
        Ok(())
    }

    #[test]
    fn atomic_json_replaces_existing_config_and_keeps_defaults() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("config.json");
        write_json_atomic(&path, &StratosConfig::default())?;
        write_json_atomic(&path, &serde_json::json!({"theme": "dark"}))?;
        let config: StratosConfig = serde_json::from_slice(&fs::read(path)?)?;
        assert_eq!(config.r2_cache_ttl_secs, 300);
        assert_eq!(config.theme.as_deref(), Some("dark"));
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlink_free_under_allows_symlinked_anchor_but_rejects_inner_symlinks() -> Result<()> {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir()?;
        let real_anchor = temp.path().join("real-cache");
        let linked_anchor = temp.path().join("linked-cache");
        fs::create_dir(&real_anchor)?;
        symlink(&real_anchor, &linked_anchor)?;
        let inner = real_anchor.join("data.json");
        fs::write(&inner, "{}")?;
        // Symlinked ancestor anchor itself is allowed.
        assert!(symlink_free_under(&linked_anchor, &linked_anchor.join("data.json")).is_ok());
        // Symlink inside the anchor is rejected.
        let inner_link = real_anchor.join("link.json");
        symlink(&inner, &inner_link)?;
        assert!(symlink_free_under(&linked_anchor, &linked_anchor.join("link.json")).is_err());
        let inner_dir_link = real_anchor.join("sub-link");
        symlink(&real_anchor, &inner_dir_link)?;
        assert!(symlink_free_under(&linked_anchor, &inner_dir_link.join("data.json")).is_err());
        // Traversal outside the anchor is rejected.
        assert!(symlink_free_under(&linked_anchor, &linked_anchor.join("../real-cache/data.json")).is_err());
        Ok(())
    }
}

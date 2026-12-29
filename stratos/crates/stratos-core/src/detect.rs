//! Local ecosystem, workflow, Git, and warm-pack detection without running builds.

use crate::{
    config,
    model::{Ecosystem, GitInfo, ToolchainInfo, WorkflowFile, WorkflowKind},
    process::{capture, COMMAND_TIMEOUT, OUTPUT_LIMIT},
};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};
use tokio::process::Command;
use toml::Value;
use url::Url;

static WRAPPER_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"gradle-([0-9][^-]*)-").unwrap());
static JAVA_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"JavaLanguageVersion\s*\.\s*of\s*\(\s*([0-9]+)\s*\)").unwrap());
static JVM_TOOLCHAIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"jvmToolchain\s*\(\s*([0-9]+)\s*\)").unwrap());
static OPTIONS_RELEASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"options\s*\.\s*release(?:\s*\.\s*set\s*\(|\s*=\s*)\s*([0-9]+)").unwrap()
});
static SOURCE_COMPAT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"sourceCompatibility\s*=?\s*(?:JavaVersion\.)?VERSION_(?:1_)?([0-9]+)").unwrap()
});
static WARM_PROPERTY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^[A-Za-z0-9_.]*(minecraft|neo|forge|loader|fabric|parchment|mappings|mc)[A-Za-z0-9_.]*=",
    )
    .unwrap()
});
static EXCLUDED_PROPERTY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.]*(mod|pack)_version=").unwrap());
static CMAKE_PACKAGES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)#[^\n]*|\b(find_package|pkg_check_modules)\s*\(([^)]*)\)").unwrap()
});

pub fn find_project_root(dir: &Path) -> PathBuf {
    let absolute = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    match absolute.ancestors().find(|dir| config::is_git_root(dir)) {
        Some(root) => root.to_path_buf(),
        None => absolute,
    }
}

/// Find the nearest build manifest within the Git root, if one exists.
pub fn find_build_root(dir: &Path, git_root: &Path) -> PathBuf {
    for candidate in dir.ancestors() {
        if ecosystem_at(candidate) != Ecosystem::Unknown {
            return candidate.to_path_buf();
        }
        if candidate == git_root {
            break;
        }
    }
    git_root.to_path_buf()
}

fn build_gradle(dir: &Path) -> Option<PathBuf> {
    ["build.gradle", "build.gradle.kts"]
        .iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file())
}

pub(crate) fn makefile(dir: &Path) -> Option<&'static str> {
    ["Makefile", "GNUmakefile", "makefile", "gcc/Makefile"]
        .into_iter()
        .find(|name| dir.join(name).is_file())
}

pub fn ecosystem_at(dir: &Path) -> Ecosystem {
    if dir.join("gradlew").is_file() && build_gradle(dir).is_some() {
        Ecosystem::MinecraftMod
    } else if dir.join("Cargo.toml").is_file() {
        Ecosystem::Rust
    } else if dir.join("CMakeLists.txt").is_file() {
        Ecosystem::CppCmake
    } else if makefile(dir).is_some() {
        Ecosystem::CppMakefile
    } else {
        Ecosystem::Unknown
    }
}

pub fn detect_project(dir: &Path) -> (Ecosystem, ToolchainInfo) {
    let workflows = if ecosystem_at(dir) == Ecosystem::Unknown {
        detect_workflows(dir)
    } else {
        Vec::new()
    };
    detect_project_with_workflows(dir, dir, &workflows)
}

pub(crate) fn detect_project_with_workflows(
    dir: &Path,
    root: &Path,
    workflows: &[WorkflowFile],
) -> (Ecosystem, ToolchainInfo) {
    let ecosystem = ecosystem_at(dir);
    let toolchain = match ecosystem {
        Ecosystem::MinecraftMod => minecraft(dir),
        Ecosystem::Rust => rust(dir),
        Ecosystem::CppCmake | Ecosystem::CppMakefile => cpp(dir, ecosystem),
        _ if has_custom_pipeline(workflows) => {
            let hub_count = workflows
                .iter()
                .filter(|workflow| workflow.uses_hub_v1)
                .count();
            let mut summary = format!(
                "Multi-job CI ({} workflows · {hub_count} hub v1)",
                workflows.len()
            );
            let nested = nested_builds(root);
            if !nested.is_empty() {
                let paths: Vec<_> = nested
                    .iter()
                    .map(|(path, _)| path.to_string_lossy())
                    .collect();
                summary.push_str(&format!(" · nested: {}", paths.join(", ")));
            }
            return (
                Ecosystem::MultiJob,
                ToolchainInfo {
                    summary,
                    ..ToolchainInfo::default()
                },
            );
        }
        _ => ToolchainInfo::default(),
    };
    (ecosystem, toolchain)
}

pub(crate) fn has_custom_pipeline(workflows: &[WorkflowFile]) -> bool {
    workflows
        .iter()
        .any(|workflow| workflow.kind == WorkflowKind::CustomMultiJob)
}

pub(crate) fn nested_builds(root: &Path) -> Vec<(PathBuf, Ecosystem)> {
    let Ok(root) = root.canonicalize() else {
        return Vec::new();
    };
    config::scan_directory(&root, 3)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|dir| {
            let path = dir.strip_prefix(&root).ok()?;
            if path.as_os_str().is_empty() {
                return None;
            }
            let kind = ecosystem_at(&dir);
            let kind = if kind == Ecosystem::Unknown && dir.join("gradlew").is_file() {
                Ecosystem::MinecraftMod
            } else {
                kind
            };
            (kind != Ecosystem::Unknown).then(|| (path.to_path_buf(), kind))
        })
        .collect()
}

fn gradle_properties(dir: &Path) -> String {
    fs::read_to_string(dir.join("gradle.properties")).unwrap_or_default()
}

fn wrapper_contents(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join("gradle/wrapper/gradle-wrapper.properties")).ok()
}

fn gradle_versions(wrapper: &str) -> impl Iterator<Item = &str> {
    wrapper
        .split('\n')
        .filter_map(|line| line.strip_prefix("distributionUrl="))
        .map(|line| {
            WRAPPER_VERSION
                .captures(line)
                .and_then(|captures| captures.get(1))
                .map_or(line, |value| value.as_str())
        })
}

/// Hash the hub's schema, wrapper version, sorted raw Gradle properties, and JDK major.
pub fn warmpack_fingerprint(dir: &Path, java_version: &str) -> String {
    fingerprint(
        wrapper_contents(dir).as_deref(),
        &gradle_properties(dir),
        java_version,
    )
}

fn fingerprint(wrapper: Option<&str>, properties: &str, java_version: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"schema=1\n");
    if let Some(wrapper) = wrapper {
        digest.update(b"gradle=");
        for (index, version) in gradle_versions(wrapper).enumerate() {
            if index != 0 {
                digest.update(b"\n");
            }
            digest.update(version);
        }
        digest.update(b"\n");
    }
    let mut selected: Vec<_> = properties
        .split('\n')
        .filter(|line| {
            WARM_PROPERTY.is_match(line)
                && !line.contains("_version_range=")
                && !EXCLUDED_PROPERTY.is_match(line)
        })
        .collect();
    selected.sort_unstable();
    for line in selected {
        digest.update(line);
        digest.update(b"\n");
    }
    digest.update(b"jdk=");
    digest.update(java_version);
    digest.update(b"\n");
    hex::encode(&digest.finalize()[..6])
}

fn minecraft(dir: &Path) -> ToolchainInfo {
    let build = build_gradle(dir)
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default();
    let props = gradle_properties(dir);
    let wrapper = wrapper_contents(dir);
    let property = |names: &[&str]| {
        props
            .lines()
            .filter_map(|line| line.split_once('='))
            .find_map(|(key, value)| {
                let value = value.trim();
                (names.contains(&key.trim()) && !value.is_empty()).then(|| value.to_owned())
            })
    };
    let lower = build.to_ascii_lowercase();
    let (loader, version) = if lower.contains("net.neoforged") {
        (
            Some("NeoForge"),
            property(&["neo_version", "neoforge_version"]),
        )
    } else if lower.contains("fabric-loom") {
        (
            Some("Fabric"),
            property(&["loader_version", "fabric_loader_version"]),
        )
    } else if lower.contains("net.minecraftforge") || lower.contains("forgegradle") {
        (
            Some("Forge"),
            property(&["forge_version", "minecraftforge_version"]),
        )
    } else {
        (None, None)
    };
    let mc_version = property(&["minecraft_version", "mc_version"]);
    let prop_java = property(&["java_version"]);
    let java = JAVA_VERSION
        .captures(&build)
        .or_else(|| JVM_TOOLCHAIN.captures(&build))
        .or_else(|| OPTIONS_RELEASE.captures(&build))
        .or_else(|| SOURCE_COMPAT.captures(&build))
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str())
        .or(prop_java.as_deref())
        .unwrap_or("21");
    let mut summary = mc_version
        .as_ref()
        .map_or_else(|| "Gradle Java".into(), |version| format!("MC {version}"));
    if let Some(loader) = loader {
        summary.push_str(" · ");
        summary.push_str(loader);
        if let Some(version) = &version {
            summary.push(' ');
            summary.push_str(version);
        }
    }
    summary.push_str(&format!(" · JDK {java}"));
    ToolchainInfo {
        summary,
        assets_key: mc_version.as_ref().map(|version| format!("mc{version}")),
        mc_version,
        loader: loader.map(str::to_owned),
        loader_version: version,
        gradle_version: wrapper
            .as_deref()
            .and_then(|text| gradle_versions(text).next())
            .map(str::to_owned),
        java_version: Some(java.into()),
        warmpack_fingerprint: Some(fingerprint(wrapper.as_deref(), &props, java)),
        mod_id: property(&["mod_id", "modId", "archives_base_name"]),
        ..ToolchainInfo::default()
    }
}

fn manifest(dir: &Path) -> Option<Value> {
    fs::read_to_string(dir.join("Cargo.toml"))
        .ok()?
        .parse()
        .ok()
}

fn collect_rust_deps(value: &Value, gui: &mut bool, apt: &mut Vec<String>) {
    let push_unique = |list: &mut Vec<String>, pkg: &str| {
        if !list.iter().any(|existing| existing == pkg) {
            list.push(pkg.to_owned());
        }
    };
    let inspect_dep = |name: &str, gui: &mut bool, apt: &mut Vec<String>| match name {
        "eframe" | "egui" | "winit" | "rfd" | "iced" | "slint" | "tao" | "wry" | "bevy"
        | "softbuffer" | "pixels" => {
            *gui = true;
            for pkg in [
                "pkg-config",
                "libxkbcommon-dev",
                "libgl1-mesa-dev",
                "libxcb-shape0-dev",
                "libxcb-xfixes0-dev",
            ] {
                push_unique(apt, pkg);
            }
        }
        "openssl-sys" | "openssl" => {
            push_unique(apt, "pkg-config");
            push_unique(apt, "libssl-dev");
        }
        "libudev-sys" | "serialport" => {
            push_unique(apt, "pkg-config");
            push_unique(apt, "libudev-dev");
        }
        "alsa-sys" | "cpal" => {
            push_unique(apt, "pkg-config");
            push_unique(apt, "libasound2-dev");
        }
        "bindgen" | "clang-sys" => {
            push_unique(apt, "libclang-dev");
        }
        _ => {}
    };
    let Some(table) = value.as_table() else {
        return;
    };
    for (key, value) in table {
        match key.as_str() {
            "dependencies" | "dev-dependencies" | "build-dependencies" => {
                if let Some(deps) = value.as_table() {
                    for (name, spec) in deps {
                        inspect_dep(name, gui, apt);
                        if let Some(pkg) = spec.get("package").and_then(Value::as_str) {
                            inspect_dep(pkg, gui, apt);
                        }
                    }
                }
            }
            "workspace" => collect_rust_deps(value, gui, apt),
            "target" => {
                if let Some(targets) = value.as_table() {
                    for target in targets.values() {
                        collect_rust_deps(target, gui, apt);
                    }
                }
            }
            _ => {}
        }
    }
}

fn workspace_paths(root: &Path, patterns: Option<&Value>) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    if let Some(patterns) = patterns.and_then(Value::as_array) {
        for pattern in patterns.iter().filter_map(Value::as_str) {
            let components: Vec<_> = pattern
                .split('/')
                .filter(|part| !part.is_empty() && *part != ".")
                .collect();
            expand_workspace(root, &components, &mut paths);
        }
    }
    paths
}

fn expand_workspace(root: &Path, pattern: &[&str], paths: &mut BTreeSet<PathBuf>) {
    let Some((part, rest)) = pattern.split_first() else {
        if root.join("Cargo.toml").is_file() {
            if let Ok(root) = root.canonicalize() {
                paths.insert(root);
            }
        }
        return;
    };
    if !part.contains(['*', '?', '[']) {
        expand_workspace(&root.join(part), rest, paths);
        return;
    }
    if *part == "**" {
        expand_workspace(root, rest, paths);
    }
    let mut expression = String::from("^");
    let mut chars = part.chars();
    while let Some(character) = chars.next() {
        match character {
            '*' => expression.push_str(".*"),
            '?' => expression.push('.'),
            '[' => {
                expression.push('[');
                for character in chars.by_ref() {
                    expression.push(character);
                    if character == ']' {
                        break;
                    }
                }
            }
            _ => expression.push_str(&regex::escape(&character.to_string())),
        }
    }
    expression.push('$');
    let Ok(matcher) = Regex::new(&expression) else {
        return;
    };
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with('.')
                && !matches!(name.as_ref(), "target" | "node_modules" | "build")
                && matcher.is_match(&name)
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                expand_workspace(
                    &entry.path(),
                    if *part == "**" { pattern } else { rest },
                    paths,
                );
            }
        }
    }
}

fn rust(dir: &Path) -> ToolchainInfo {
    let Some(manifest_value) = manifest(dir) else {
        return ToolchainInfo {
            summary: "Rust · unreadable manifest".into(),
            ..ToolchainInfo::default()
        };
    };
    let workspace = manifest_value.get("workspace");
    let package = manifest_value.get("package");
    let msrv = package
        .and_then(|package| package.get("rust-version"))
        .and_then(Value::as_str)
        .or_else(|| {
            workspace.and_then(|workspace| workspace.get("package")?.get("rust-version")?.as_str())
        });
    let mut summary = msrv.map_or_else(
        || "Rust stable".into(),
        |version| format!("Rust · MSRV {version}"),
    );
    let mut members = BTreeSet::new();
    if let Some(workspace) = workspace {
        members = workspace_paths(dir, workspace.get("members"));
        let excluded = workspace_paths(dir, workspace.get("exclude"));
        members.retain(|path| !excluded.contains(path));
        if package.is_some() {
            members.insert(dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf()));
        }
        let count = members.len();
        let noun = if count == 1 { "crate" } else { "crates" };
        summary.push_str(&format!(" · workspace ({count} {noun})"));
    }
    let mut gui = false;
    let mut detected_apt_deps = Vec::new();
    collect_rust_deps(&manifest_value, &mut gui, &mut detected_apt_deps);
    for member in members.iter().filter_map(|path| manifest(path)) {
        collect_rust_deps(&member, &mut gui, &mut detected_apt_deps);
    }
    ToolchainInfo {
        summary,
        rust_msrv: msrv.map(str::to_owned),
        rust_workspace_members: members.len(),
        has_gui_deps: gui,
        detected_apt_deps,
        ..ToolchainInfo::default()
    }
}

fn has_cubemx_ioc(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ioc"))
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
    })
}

fn cpp(dir: &Path, ecosystem: Ecosystem) -> ToolchainInfo {
    let cmake = ecosystem == Ecosystem::CppCmake;
    let name = if cmake {
        "CMakeLists.txt"
    } else {
        makefile(dir).unwrap_or("Makefile")
    };
    let text = fs::read_to_string(dir.join(name))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let toolchain_file = if cmake && dir.join("cmake/gcc-arm-none-eabi.cmake").is_file() {
        Some("cmake/gcc-arm-none-eabi.cmake".to_owned())
    } else {
        None
    };
    let cubemx = cmake && (toolchain_file.is_some() || has_cubemx_ioc(dir));
    let stm32 = cubemx || text.contains("stm32");
    let embedded = stm32 || text.contains("cortex-m") || text.contains("arm-none-eabi");
    let summary = if embedded {
        format!(
            "{} · arm-none-eabi · {}",
            if stm32 { "STM32" } else { "Embedded" },
            if cmake { "CMake" } else { "Make" }
        )
    } else if cmake {
        "C++ CMake · Release".into()
    } else if text.contains("g++") {
        "C++ Make · g++".into()
    } else if text.contains("gcc") {
        "C++ Make · GCC".into()
    } else {
        "C++ Make".into()
    };
    let mut detected_apt_deps = Vec::new();
    if embedded {
        detected_apt_deps
            .extend(["gcc-arm-none-eabi", "libnewlib-arm-none-eabi"].map(str::to_owned));
    }
    if cmake {
        detected_apt_deps.extend(cmake_apt_deps(&text).map(str::to_owned));
    }
    ToolchainInfo {
        summary,
        is_embedded: embedded,
        detected_apt_deps,
        toolchain_file,
        ..ToolchainInfo::default()
    }
}

fn cmake_apt_deps(text: &str) -> impl Iterator<Item = &'static str> + '_ {
    let packages: BTreeSet<_> = CMAKE_PACKAGES
        .captures_iter(text)
        .filter_map(|captures| Some((captures.get(1)?.as_str(), captures.get(2)?.as_str())))
        .flat_map(|(command, args)| {
            args.lines()
                .flat_map(|line| {
                    line.split('#')
                        .next()
                        .unwrap_or_default()
                        .split_ascii_whitespace()
                })
                .enumerate()
                .filter(move |(index, _)| (command == "find_package") == (*index == 0))
                .map(|(_, arg)| {
                    arg.trim_matches('"')
                        .split(['<', '>', '='])
                        .next()
                        .unwrap_or_default()
                })
        })
        .collect();
    [
        (&["opencv", "opencv4"][..], "libopencv-dev"),
        (&["eigen3"][..], "libeigen3-dev"),
        (&["boost"][..], "libboost-dev"),
        (&["protobuf"][..], "libprotobuf-dev"),
        (&["yaml-cpp"][..], "libyaml-cpp-dev"),
        (&["gtest"][..], "libgtest-dev"),
    ]
    .into_iter()
    .filter_map(move |(aliases, package)| {
        aliases
            .iter()
            .any(|alias| packages.contains(alias))
            .then_some(package)
    })
}

pub fn detect_workflows(dir: &Path) -> Vec<WorkflowFile> {
    let Ok(entries) = fs::read_dir(dir.join(".github/workflows")) else {
        return Vec::new();
    };
    let mut workflows: Vec<_> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let file_name = path.file_name()?.to_str()?;
            if !entry.file_type().ok()?.is_file()
                || !matches!(path.extension()?.to_str()?, "yml" | "yaml")
            {
                return None;
            }
            let text = fs::read_to_string(&path).ok()?;
            Some(classify_workflow(file_name, &text))
        })
        .collect();
    workflows.sort_unstable_by(|left, right| left.file_name.cmp(&right.file_name));
    workflows
}

fn yaml_scalar(value: &str) -> &str {
    let value = value.trim();
    if let Some(quote) = value
        .chars()
        .next()
        .filter(|character| matches!(character, '\'' | '"'))
    {
        let body = &value[1..];
        body.rsplit_once(quote).map_or(body, |(body, _)| body)
    } else {
        value
            .split_once(" #")
            .map_or(value, |(body, _)| body.trim_end())
    }
}

fn is_hub_reusable_ref(value: &str) -> bool {
    let Some((slug, rest)) = value.split_once("/.github/workflows/") else {
        return false;
    };
    if !valid_slug(slug) {
        return false;
    }
    let Some((workflow, git_ref)) = rest.split_once('@') else {
        return false;
    };
    matches!(
        workflow,
        "reusable-build.yml"
            | "reusable-warm-cache.yml"
            | "reusable-headless.yml"
            | "reusable-rust.yml"
            | "reusable-cpp.yml"
    ) && !git_ref.is_empty()
        && !git_ref
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
}

fn classify_workflow(file_name: &str, text: &str) -> WorkflowFile {
    let mut display_name = file_name;
    let mut uses_hub_v1 = false;
    let mut jobs_indent = None;
    let mut first_job_indent = None;
    let mut block_indent = None;
    let mut jobs = 0;
    let mut pipeline = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if block_indent.is_some_and(|level| indent > level) {
            continue;
        }
        block_indent = None;
        let line = trimmed.strip_prefix("- ").unwrap_or(trimmed);
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if value.trim_start().starts_with(['|', '>']) {
            block_indent = Some(indent);
        }
        let key = yaml_scalar(key);
        let value = yaml_scalar(value);
        if key == "uses" && is_hub_reusable_ref(value) {
            uses_hub_v1 = true;
        }
        if indent == 0 && key == "name" && !value.is_empty() {
            display_name = value;
        }
        if jobs_indent.is_some_and(|level| indent <= level) {
            jobs_indent = None;
        }
        if key == "jobs" && indent == 0 {
            jobs_indent = Some(indent);
        } else if jobs_indent.is_some() {
            let job_indent = *first_job_indent.get_or_insert(indent);
            if indent == job_indent {
                jobs += 1;
            } else if matches!(key, "needs" | "matrix") {
                pipeline = true;
            }
        }
    }
    let kind = match file_name.rsplit_once('.').map(|(stem, _)| stem) {
        Some("hub-build") => WorkflowKind::HubBuild,
        Some("hub-warm") => WorkflowKind::HubWarm,
        Some("hub-headless") => WorkflowKind::HubHeadless,
        Some("hub-rust") => WorkflowKind::HubRust,
        Some("hub-cpp") => WorkflowKind::HubCpp,
        _ if pipeline || jobs > 1 => WorkflowKind::CustomMultiJob,
        _ => WorkflowKind::CustomOther,
    };
    WorkflowFile {
        file_name: file_name.into(),
        display_name: display_name.into(),
        kind,
        uses_hub_v1,
    }
}

pub(crate) fn valid_slug(slug: &str) -> bool {
    let Some((owner, repo)) = slug.split_once('/') else {
        return false;
    };
    [owner, repo].into_iter().all(|part| {
        !part.is_empty()
            && !matches!(part, "." | "..")
            && !part.starts_with('-')
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    })
}

pub fn parse_github_remote(remote: &str) -> Option<String> {
    let remote = remote.trim();
    let path = if remote.contains("://") {
        let url = Url::parse(remote).ok()?;
        if !matches!(url.scheme(), "https" | "http" | "ssh" | "git")
            || !matches!(url.host_str(), Some("github.com" | "ssh.github.com"))
        {
            return None;
        }
        url.path().trim_matches('/').to_owned()
    } else {
        let (host, path) = remote.split_once(':')?;
        let host = host.rsplit('@').next()?;
        if !host.eq_ignore_ascii_case("github.com") {
            return None;
        }
        path.trim_matches('/').to_owned()
    };
    let slug = path.strip_suffix(".git").unwrap_or(&path);
    valid_slug(slug).then(|| slug.to_owned())
}

fn public_remote(remote: &str) -> Option<String> {
    if !remote.contains("://") {
        return (!remote.contains(['\r', '\n'])).then(|| remote.to_owned());
    }
    let mut url = Url::parse(remote).ok()?;
    url.set_password(None).ok()?;
    if url.scheme() != "ssh" || url.username() != "git" {
        url.set_username("").ok()?;
    }
    url.set_query(None);
    url.set_fragment(None);
    Some(url.into())
}

pub fn read_git_origin_slug(hub_root: &Path) -> Option<String> {
    let git_entry = hub_root.join(".git");
    let config_path = if git_entry.is_dir() {
        git_entry.join("config")
    } else if git_entry.is_file() {
        let content = fs::read_to_string(&git_entry).ok()?;
        let gitdir = content.trim().strip_prefix("gitdir:")?.trim();
        let resolved = if Path::new(gitdir).is_absolute() {
            PathBuf::from(gitdir)
        } else {
            hub_root.join(gitdir)
        };
        let commondir = fs::read_to_string(resolved.join("commondir")).ok();
        let base = commondir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|rel| resolved.join(rel))
            .unwrap_or(resolved);
        base.join("config")
    } else {
        return None;
    };
    let text = fs::read_to_string(config_path).ok()?;
    let mut in_origin = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_origin = trimmed == r#"[remote "origin"]"#;
            continue;
        }
        if in_origin {
            if let Some((key, val)) = trimmed.split_once('=') {
                if key.trim().eq_ignore_ascii_case("url") {
                    return parse_github_remote(val.trim());
                }
            }
        }
    }
    None
}

fn parse_porcelain_v2(raw: &str) -> (Option<String>, Option<String>, usize, u32, u32) {
    let mut branch = None;
    let mut commit_short = None;
    let mut dirty_files = 0usize;
    let mut ahead = 0u32;
    let mut behind = 0u32;
    let mut records = raw.split_terminator('\0');
    while let Some(record) = records.next() {
        if let Some(header) = record.strip_prefix("# ") {
            if let Some(oid) = header.strip_prefix("branch.oid ") {
                if oid != "(initial)" && !oid.is_empty() {
                    commit_short = Some(oid[..oid.len().min(7)].to_owned());
                }
            } else if let Some(head) = header.strip_prefix("branch.head ") {
                if head != "(detached)" && !head.is_empty() {
                    branch = Some(head.to_owned());
                }
            } else if let Some(ab) = header.strip_prefix("branch.ab ") {
                for part in ab.split_whitespace() {
                    if let Some(n) = part.strip_prefix('+') {
                        ahead = n.parse().unwrap_or(0);
                    } else if let Some(n) = part.strip_prefix('-') {
                        behind = n.parse().unwrap_or(0);
                    }
                }
            }
        } else if let Some(first) = record.as_bytes().first() {
            match first {
                b'1' | b'u' | b'?' => dirty_files += 1,
                b'2' => {
                    dirty_files += 1;
                    // Rename/copy entries carry the original path as the next NUL-separated record.
                    records.next();
                }
                _ => {}
            }
        }
    }
    (branch, commit_short, dirty_files, ahead, behind)
}

pub async fn inspect_git(dir: &Path) -> GitInfo {
    async fn git(dir: &Path, args: &[&str]) -> Option<String> {
        let mut command = Command::new("git");
        command
            .current_dir(dir)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0");
        let output = capture(
            command,
            "git inspection",
            COMMAND_TIMEOUT,
            OUTPUT_LIMIT,
            None,
        )
        .await
        .ok()?;
        (output.status.success() && !output.truncated).then(|| {
            String::from_utf8_lossy(&output.stdout)
                .trim_end_matches(['\r', '\n'])
                .to_owned()
        })
    }
    let root = find_project_root(dir);
    if !config::is_git_root(&root) {
        return GitInfo {
            root,
            ..GitInfo::default()
        };
    }
    let (status, remote) = tokio::join!(
        git(&root, &["status", "--porcelain=v2", "--branch", "-z"]),
        git(&root, &["remote", "get-url", "origin"]),
    );
    let (branch, commit_short, dirty_files, ahead, behind) =
        parse_porcelain_v2(status.as_deref().unwrap_or_default());
    GitInfo {
        is_git_repo: true,
        root,
        branch,
        commit_short,
        dirty_files,
        ahead,
        behind,
        remote_slug: remote.as_deref().and_then(parse_github_remote),
        remote_url: remote.as_deref().and_then(public_remote),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmake_dependencies_cover_find_package_and_pkg_config_without_duplicates(
    ) -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        fs::write(
            temp.path().join("CMakeLists.txt"),
            concat!(
                "# find_package(OpenSSL)\nfind_package(OpenCV)\nFIND_PACKAGE ( Eigen3 REQUIRED )\n",
                "find_package(Boost COMPONENTS filesystem)\nfind_package(\"Protobuf\")\n",
                "pkg_check_modules(YAML REQUIRED\n  YAML-CPP>=0.7 opencv4)\n",
                "find_package(GTest)\nfind_package(Eigen3)\n",
            ),
        )?;
        let (ecosystem, toolchain) = detect_project(temp.path());
        assert_eq!(ecosystem, Ecosystem::CppCmake);
        assert_eq!(
            toolchain.detected_apt_deps,
            [
                "libopencv-dev",
                "libeigen3-dev",
                "libboost-dev",
                "libprotobuf-dev",
                "libyaml-cpp-dev",
                "libgtest-dev"
            ]
        );
        fs::write(temp.path().join("CMakeLists.txt"), "# find_package(OpenCV)\nfind_package(NotEigen3)\npkg_check_modules(Boost REQUIRED otherlib)\n")?;
        assert!(detect_project(temp.path()).1.detected_apt_deps.is_empty());
        Ok(())
    }

    #[test]
    fn multi_job_summary_counts_workflows_and_ignores_nested_build_outputs() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        fs::create_dir_all(root.join(".github/workflows"))?;
        fs::write(root.join(".github/workflows/pipeline.yml"), "jobs:\n  build:\n    uses: example/dev-build-hub/.github/workflows/reusable-cpp.yml@v1\n  test:\n    needs: build\n")?;
        fs::write(
            root.join(".github/workflows/check.yml"),
            "jobs:\n  check:\n    runs-on: ubuntu-latest\n",
        )?;
        for path in [
            "stack/planner/src",
            ".git/hidden",
            "target/cmake",
            "build/extra",
            "node_modules/extra",
            "too/deep/for/scan",
        ] {
            fs::create_dir_all(root.join(path))?;
            fs::write(root.join(path).join("CMakeLists.txt"), "project(example)")?;
        }
        let (ecosystem, toolchain) = detect_project(root);
        assert_eq!(ecosystem, Ecosystem::MultiJob);
        assert_eq!(
            toolchain.summary,
            "Multi-job CI (2 workflows · 1 hub v1) · nested: stack/planner/src"
        );
        Ok(())
    }
    use anyhow::Result;

    #[test]
    fn fixture_and_minecraft_fingerprint_match_the_hub_schema() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let fixture = dir.path().join("fixture");
        fs::create_dir_all(fixture.join("gradle/wrapper"))?;
        fs::write(fixture.join("gradlew"), "")?;
        fs::write(fixture.join("build.gradle"), "plugins { id 'java' }\n")?;
        fs::write(
            fixture.join("gradle/wrapper/gradle-wrapper.properties"),
            "distributionUrl=https\\://services.gradle.org/distributions/gradle-9.2.0-bin.zip\n",
        )?;
        let (ecosystem, fixture_info) = detect_project(&fixture);
        assert_eq!(ecosystem, Ecosystem::MinecraftMod);
        assert_eq!(fixture_info.gradle_version.as_deref(), Some("9.2.0"));
        assert_eq!(
            fixture_info.warmpack_fingerprint.as_deref(),
            Some("7a28284947ab")
        );
        let hub_fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/fixture");
        if hub_fixture.join("gradlew").is_file() {
            assert_eq!(
                warmpack_fingerprint(&hub_fixture, "21"),
                warmpack_fingerprint(&fixture, "21")
            );
        }
        let path = dir.path();
        fs::create_dir_all(path.join("gradle/wrapper"))?;
        fs::write(path.join("gradlew"), "")?;
        fs::write(
            path.join("build.gradle.kts"),
            "id(\"net.neoforged.moddev\")\nlanguageVersion.set(JavaLanguageVersion.of(17))",
        )?;
        fs::write(
            path.join("gradle/wrapper/gradle-wrapper.properties"),
            "distributionUrl=https\\://example.invalid/gradle-9.2.0-bin.zip\n",
        )?;
        fs::write(path.join("gradle.properties"), "neo_version=21.1.233\nmod_id=demo\nminecraft_version=1.21.1\nloader_version_range=[1,)\nmc_mod_version=1\n")?;
        let (_, info) = detect_project(path);
        assert_eq!(info.summary, "MC 1.21.1 · NeoForge 21.1.233 · JDK 17");
        assert_eq!(info.assets_key.as_deref(), Some("mc1.21.1"));
        assert_eq!(info.mod_id.as_deref(), Some("demo"));
        let expected = hex::encode(Sha256::digest(
            b"schema=1\ngradle=9.2.0\nminecraft_version=1.21.1\nneo_version=21.1.233\njdk=17\n",
        ));
        assert_eq!(info.warmpack_fingerprint.as_deref(), Some(&expected[..12]));
        fs::write(
            path.join("gradle.properties"),
            "minecraft_version=1.21.1\nneo_version=21.1.233\nloader_version_range=[2,)\n",
        )?;
        assert_eq!(warmpack_fingerprint(path, "17"), expected[..12]);
        Ok(())
    }

    #[test]
    fn detects_workspace_globs_msrv_and_member_gui_dependencies() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        fs::write(path.join("Cargo.toml"), "[workspace]\nmembers = ['crates/*']\nexclude = ['crates/skip']\n[workspace.package]\nrust-version = '1.85'\n")?;
        for name in ["app", "lib", "skip"] {
            fs::create_dir_all(path.join("crates").join(name))?;
            fs::write(
                path.join("crates").join(name).join("Cargo.toml"),
                if name == "app" {
                    "[target.'cfg(unix)'.dependencies]\nwindow = { package='winit', version='0.30' }\n"
                } else {
                    "[package]\nname='lib'\n"
                },
            )?;
        }
        let (ecosystem, info) = detect_project(path);
        assert_eq!(ecosystem, Ecosystem::Rust);
        assert_eq!(info.rust_workspace_members, 2);
        assert_eq!(info.rust_msrv.as_deref(), Some("1.85"));
        assert!(info.has_gui_deps);
        assert!(info.detected_apt_deps.contains(&"libxkbcommon-dev".into()));
        Ok(())
    }

    #[test]
    fn detects_cmake_and_make_cross_builds() -> Result<()> {
        let dir = tempfile::tempdir()?;
        fs::write(dir.path().join("CMakeLists.txt"), "project(STM32Demo)\n")?;
        let (ecosystem, info) = detect_project(dir.path());
        assert_eq!(ecosystem, Ecosystem::CppCmake);
        assert!(info.is_embedded);
        fs::remove_file(dir.path().join("CMakeLists.txt"))?;
        fs::create_dir(dir.path().join("gcc"))?;
        fs::write(dir.path().join("gcc/Makefile"), "CC := arm-none-eabi-gcc\n")?;
        let (ecosystem, info) = detect_project(dir.path());
        assert_eq!(ecosystem, Ecosystem::CppMakefile);
        assert!(info.is_embedded);
        assert_eq!(info.detected_apt_deps.len(), 2);
        Ok(())
    }

    #[test]
    fn classifies_workflows_and_parses_only_github_origins() {
        let content = "name: 'Build # then test'\njobs:\n  build:\n    uses: \"custom-org/custom-hub/.github/workflows/reusable-cpp.yml@main\" # hub\n  test:\n    needs: build\n    strategy:\n      matrix:\n        mode: [a, b]\n";
        let workflow = classify_workflow("pipeline.yaml", content);
        assert_eq!(workflow.kind, WorkflowKind::CustomMultiJob);
        assert_eq!(workflow.display_name, "Build # then test");
        assert!(workflow.uses_hub_v1);
        assert!(!is_hub_reusable_ref("example/other/.github/workflows/custom.yml@v1"));
        assert!(!is_hub_reusable_ref("bad slug/.github/workflows/reusable-cpp.yml@v1"));
        let script = "jobs:\n  job:\n    steps:\n      - run: |\n          uses: example/dev-build-hub/.github/workflows/reusable-cpp.yml@v1\n          needs: fake\n";
        let workflow = classify_workflow("script.yml", script);
        assert_eq!(workflow.kind, WorkflowKind::CustomOther);
        assert!(!workflow.uses_hub_v1);
        assert_eq!(
            classify_workflow("hub-rust.yml", "").kind,
            WorkflowKind::HubRust
        );
        for remote in [
            "https://github.com/example/demo.git",
            "git@github.com:example/demo.git",
            "ssh://git@ssh.github.com:443/example/demo.git",
        ] {
            assert_eq!(parse_github_remote(remote).as_deref(), Some("example/demo"));
        }
        assert!(
            parse_github_remote("https://github.com.example.invalid/example/demo.git").is_none()
        );
        assert!(parse_github_remote("git@github.com:example/demo/extra").is_none());
        assert_eq!(
            public_remote("https://sample:secret@github.com/example/demo.git?token=secret")
                .as_deref(),
            Some("https://github.com/example/demo.git")
        );
    }

    #[test]
    fn parses_porcelain_v2_and_extended_ecosystems() -> Result<()> {
        let (branch, commit, dirty, ahead, behind) = parse_porcelain_v2(
            "# branch.oid 0123456789abcdef\0# branch.head main\0# branch.ab +3 -2\x001 .M N... 100644 100644 100644 a b foo.rs\x002 R. N... 100644 100644 100644 a b R100 new.rs\0old.rs\0? untracked.txt\0",
        );
        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(commit.as_deref(), Some("0123456"));
        assert_eq!((dirty, ahead, behind), (3, 3, 2));
        let (branch, commit, dirty, ahead, behind) =
            parse_porcelain_v2("# branch.oid (initial)\0# branch.head master\0");
        assert_eq!(branch.as_deref(), Some("master"));
        assert_eq!(commit, None);
        assert_eq!((dirty, ahead, behind), (0, 0, 0));
        let (branch, commit, _, _, _) =
            parse_porcelain_v2("# branch.oid deadbeef0000\0# branch.head (detached)\0");
        assert_eq!(branch, None);
        assert_eq!(commit.as_deref(), Some("deadbee"));

        let dir = tempfile::tempdir()?;
        let mc = dir.path().join("mc");
        fs::create_dir_all(&mc)?;
        fs::write(mc.join("gradlew"), "")?;
        fs::write(mc.join("build.gradle.kts"), "kotlin { jvmToolchain(17) }\n")?;
        fs::write(mc.join("gradle.properties"), "modId=samplemod\n")?;
        let (_, info) = detect_project(&mc);
        assert_eq!(info.java_version.as_deref(), Some("17"));
        assert_eq!(info.mod_id.as_deref(), Some("samplemod"));

        let rust_sys = dir.path().join("rust-sys");
        fs::create_dir_all(&rust_sys)?;
        fs::write(
            rust_sys.join("Cargo.toml"),
            "[package]\nname = 'sysdemo'\n[dependencies]\niced = '0.13'\nopenssl = '0.10'\nserialport = '4'\ncpal = '0.15'\nbindgen = '0.70'\n",
        )?;
        let (_, info) = detect_project(&rust_sys);
        assert!(info.has_gui_deps);
        for dep in [
            "pkg-config",
            "libxkbcommon-dev",
            "libssl-dev",
            "libudev-dev",
            "libasound2-dev",
            "libclang-dev",
        ] {
            assert!(
                info.detected_apt_deps.contains(&dep.to_owned()),
                "missing {dep} in {:?}",
                info.detected_apt_deps
            );
        }

        let cubemx = dir.path().join("cubemx");
        fs::create_dir_all(cubemx.join("cmake"))?;
        fs::write(cubemx.join("CMakeLists.txt"), "project(firmware)\n")?;
        fs::write(cubemx.join("board.ioc"), "")?;
        fs::write(cubemx.join("cmake/gcc-arm-none-eabi.cmake"), "")?;
        let (_, info) = detect_project(&cubemx);
        assert!(info.is_embedded);
        assert_eq!(
            info.toolchain_file.as_deref(),
            Some("cmake/gcc-arm-none-eabi.cmake")
        );
        assert!(info.detected_apt_deps.contains(&"gcc-arm-none-eabi".into()));

        let gnumake = dir.path().join("gnumake");
        fs::create_dir_all(&gnumake)?;
        fs::write(gnumake.join("GNUmakefile"), "all:\n")?;
        assert_eq!(detect_project(&gnumake).0, Ecosystem::CppMakefile);
        Ok(())
    }
}

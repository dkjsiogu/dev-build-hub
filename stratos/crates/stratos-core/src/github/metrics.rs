use crate::model::{CacheBackend, CacheMetric};
use regex::Regex;
use serde_json::Value;
use std::{collections::HashMap, fs::File, io::Read, path::Path, sync::LazyLock};

pub(super) const MAX_LOG_ARTIFACT: u64 = 5_000_000;

static SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"=== dev-build-hub \([^\n]+\) 汇总：[^\n]*?sccache=(r2|local|disabled)\s*\|\s*命中\s+(\d+)/(\d+)\s+\(([0-9.]+)%\)").unwrap()
});
static TABLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bCache (hits|misses)[ \t]+(\d+)\s*$").unwrap());
static TASK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r">\s+Task\s+(\S+)(?:\s+([A-Z-]+))?\s*$").unwrap());
static RATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\bcacheHitRatePct"?\s*[:=]\s*([0-9.]+)"#).unwrap());

/// Find the hub's explicit sccache summary, its table fallback, or Gradle cache telemetry.
pub fn parse_cache_metrics(log_text: &str) -> Option<CacheMetric> {
    parse_lines(log_text.lines())
}

/// Read the cache counters emitted by the reusable C++, Rust, and Gradle workflows.
pub fn parse_stats_json(json_str: &str) -> Option<CacheMetric> {
    let stats: Value = serde_json::from_str(json_str).ok()?;
    let rate = stats["cacheHitRatePct"]
        .as_f64()
        .filter(|rate| (0.0..=100.0).contains(rate));
    let (backend, hits, misses, config) = if stats["sccacheMode"].is_string()
        || stats["cacheHits"].is_u64()
        || stats["cacheMisses"].is_u64()
    {
        (
            sccache_backend(stats["sccacheMode"].as_str().unwrap_or_default()),
            stats["cacheHits"].as_u64().unwrap_or_default(),
            stats["cacheMisses"].as_u64().unwrap_or_default(),
            None,
        )
    } else {
        let hits = stats["tasks"]["fromCache"].as_u64()?;
        let misses = stats["tasks"]["executed"].as_u64().unwrap_or_default();
        let config = match stats["configurationCache"]["status"].as_str() {
            Some("reused") => Some(true),
            Some("stored" | "recalculated") => Some(false),
            _ => None,
        };
        (CacheBackend::GradleRemote, hits, misses, config)
    };
    Some(metric(backend, hits, misses, rate, config))
}

fn sccache_backend(mode: &str) -> CacheBackend {
    match mode {
        "r2" => CacheBackend::R2,
        "local" => CacheBackend::LocalFallback,
        "disabled" => CacheBackend::Disabled,
        _ => CacheBackend::Unknown,
    }
}

fn read_text(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_LOG_ARTIFACT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_LOG_ARTIFACT).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

pub(super) fn artifact_stats(files: &[std::path::PathBuf]) -> Option<CacheMetric> {
    files
        .iter()
        .filter(|file| {
            file.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name == "hub-stats.json"
                        || (name.starts_with("hub-") && name.ends_with("-stats.json"))
                })
        })
        .find_map(|file| parse_stats_json(&read_text(file)?))
}

pub(super) fn artifact_logs(files: &[std::path::PathBuf]) -> impl Iterator<Item = String> + '_ {
    files
        .iter()
        .filter(|file| {
            file.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("hub-") && name.ends_with(".log"))
        })
        .filter_map(|file| read_text(file))
}

pub(super) fn parse_lines<'a>(lines: impl Iterator<Item = &'a str>) -> Option<CacheMetric> {
    let mut explicit = None;
    let mut hits = None;
    let mut misses = None;
    let mut backend = CacheBackend::Unknown;
    let mut config = None;
    let mut gradle_rate = None;
    let mut tasks = HashMap::new();
    for line in lines {
        if let Some(fields) = SUMMARY.captures(line) {
            if let (Ok(hits), Ok(total)) = (fields[2].parse::<u64>(), fields[3].parse::<u64>()) {
                explicit = Some(metric(
                    sccache_backend(&fields[1]),
                    hits,
                    total.saturating_sub(hits),
                    valid_rate(&fields[4]),
                    None,
                ));
            }
        } else if line.contains("Cache ") {
            if let Some(fields) = TABLE.captures(line) {
                if &fields[1] == "hits" {
                    hits = fields[2].parse().ok();
                } else {
                    misses = fields[2].parse().ok();
                }
            }
        }
        if line.contains("sccache 已直连 R2") {
            backend = CacheBackend::R2;
        } else if line.contains("本地磁盘 sccache") {
            backend = CacheBackend::LocalFallback;
        } else if line.contains("禁用编译缓存") || line.contains("不启用编译缓存") {
            backend = CacheBackend::Disabled;
        }
        if line.contains("Reusing configuration cache")
            || line.contains("Configuration cache entry reused")
        {
            config = Some(true);
        } else if line.contains("Configuration cache entry stored")
            || line.contains("configuration cache cannot be reused")
        {
            config = Some(false);
        }
        if line.contains("cacheHitRatePct") {
            if let Some(fields) = RATE.captures(line) {
                gradle_rate = valid_rate(&fields[1]);
            }
        }
        if line.contains("Task ") {
            if let Some(fields) = TASK.captures(line) {
                if let Some(name) = fields.get(1) {
                    tasks.insert(name.as_str(), fields.get(2).map(|suffix| suffix.as_str()));
                }
            }
        }
    }
    if explicit.is_some() {
        return explicit;
    }
    if hits.is_some() || misses.is_some() || backend != CacheBackend::Unknown {
        return Some(metric(
            backend,
            hits.unwrap_or(0),
            misses.unwrap_or(0),
            None,
            None,
        ));
    }
    let hits = tasks
        .values()
        .filter(|state| **state == Some("FROM-CACHE"))
        .count() as u64;
    let misses = tasks.values().filter(|state| state.is_none()).count() as u64;
    (config.is_some() || gradle_rate.is_some() || hits > 0 || misses > 0).then(|| {
        metric(
            CacheBackend::GradleRemote,
            hits,
            misses,
            gradle_rate,
            config,
        )
    })
}

fn valid_rate(raw: &str) -> Option<f64> {
    let rate = raw.parse().ok()?;
    (0.0..=100.0).contains(&rate).then_some(rate)
}

fn metric(
    backend: CacheBackend,
    hits: u64,
    misses: u64,
    rate: Option<f64>,
    config: Option<bool>,
) -> CacheMetric {
    let total = hits.saturating_add(misses);
    let rate =
        rate.or_else(|| (total > 0).then(|| (hits as f64 * 1000.0 / total as f64).round() / 10.0));
    let mut summary_label = match (backend, config) {
        (CacheBackend::R2, _) => "R2",
        (CacheBackend::LocalFallback, _) => "Local",
        (CacheBackend::GradleRemote, Some(true)) => "Gradle CC 复用",
        (CacheBackend::GradleRemote, Some(false)) => "Gradle CC 未复用",
        (CacheBackend::GradleRemote, None) => "Gradle",
        (CacheBackend::Disabled, _) => "Disabled",
        _ => "sccache",
    }
    .to_owned();
    if let Some(rate) = rate {
        if backend == CacheBackend::GradleRemote && config.is_some() {
            summary_label.push_str(" ·");
        }
        summary_label.push_str(&format!(" {rate:.1}%"));
    }
    if backend == CacheBackend::R2 && total > 0 {
        summary_label.push_str(&format!(" ({hits}/{total})"));
    }
    CacheMetric {
        backend,
        hits,
        misses,
        hit_rate_pct: rate,
        config_cache_reused: config,
        summary_label,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cpp_rust_and_gradle_stats_json() {
        let cpp = parse_stats_json(
            r#"{"sccacheMode":"r2","cacheHits":45,"cacheMisses":0,"cacheHitRatePct":100.0}"#,
        )
        .unwrap();
        assert_eq!(cpp.backend, CacheBackend::R2);
        assert_eq!(cpp.summary_label, "R2 100.0% (45/45)");
        let rust =
            parse_stats_json(r#"{"sccacheMode":"local","cacheHits":9,"cacheMisses":1}"#).unwrap();
        assert_eq!(rust.summary_label, "Local 90.0%");
        let gradle = parse_stats_json(r#"{"tasks":{"fromCache":6,"executed":2,"upToDate":9},"configurationCache":{"status":"reused"},"cacheHitRatePct":75.0}"#).unwrap();
        assert_eq!(
            (gradle.hits, gradle.misses, gradle.hit_rate_pct),
            (6, 2, Some(75.0))
        );
        assert_eq!(gradle.config_cache_reused, Some(true));
        assert!(parse_stats_json("{} ").is_none());
        assert!(parse_stats_json("invalid json").is_none());
    }

    #[test]
    fn parses_sccache_explicit_and_table_fallback() {
        let explicit = parse_cache_metrics("build\tstep\t2026-01-01T00:00:00Z === dev-build-hub (rust) 汇总：SUCCESSFUL | 墙钟 4s | sccache=r2 | 命中 45/45 (100.0%) ===").unwrap();
        assert_eq!(explicit.backend, CacheBackend::R2);
        assert_eq!(explicit.summary_label, "R2 100.0% (45/45)");
        let table = parse_cache_metrics("使用本地磁盘 sccache\nCache hits                        9\nCache hits (Rust)                 7\nCache misses                      1\n").unwrap();
        assert_eq!(table.backend, CacheBackend::LocalFallback);
        assert_eq!(table.summary_label, "Local 90.0%");
        assert_eq!(table.misses, 1);
    }

    #[test]
    fn parses_gradle_cache_and_excludes_unrelated_task_states() {
        let gradle = parse_cache_metrics("Reusing configuration cache.\nbuild\tstep\t2026-01-01T00:00:00Z > Task :compileJava FROM-CACHE\n> Task :compileJava FROM-CACHE\n> Task :jar\n> Task :resources UP-TO-DATE\nConfiguration cache entry reused.\n").unwrap();
        assert_eq!(gradle.hits, 1);
        assert_eq!(gradle.misses, 1);
        assert_eq!(gradle.hit_rate_pct, Some(50.0));
        assert_eq!(gradle.config_cache_reused, Some(true));
        let stored =
            parse_cache_metrics("Configuration cache entry stored.\n{\"cacheHitRatePct\":82}")
                .unwrap();
        assert_eq!(stored.config_cache_reused, Some(false));
        assert_eq!(stored.hit_rate_pct, Some(82.0));
        assert!(parse_cache_metrics("unrelated output").is_none());
    }
}

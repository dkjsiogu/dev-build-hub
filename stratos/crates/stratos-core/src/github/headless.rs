use crate::{
    config,
    model::{HeadlessReport, ScenarioCheck, ScenarioVerdict},
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const SUMMARY: &str = "hub-headless-summary.json";
const MAX_JSON: usize = 4 * 1024 * 1024;

pub(super) fn artifact_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        if !config::symlink_free_metadata(&dir).is_ok_and(|metadata| metadata.is_dir()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Ok(kind) = entry.file_type() {
                if kind.is_dir() {
                    pending.push(entry.path());
                } else if kind.is_file() {
                    files.push(entry.path());
                }
            }
        }
    }
    files.sort_unstable();
    files
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let (file, _) = config::open_regular_file(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_JSON as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= MAX_JSON)
        .then(|| serde_json::from_slice(&bytes).ok())
        .flatten()
}

#[derive(Deserialize)]
struct Summary {
    result: String,
    scenarios: Vec<SummaryRow>,
}

#[derive(Deserialize)]
struct SummaryRow {
    scenario: String,
    status: String,
    #[serde(default)]
    checks: String,
    #[serde(default)]
    detail: String,
}

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Validation {
    status: String,
    completion: Option<bool>,
    checks: Vec<Check>,
    checks_waiver: Option<Value>,
}

impl Default for Validation {
    fn default() -> Self {
        Self {
            status: "UNKNOWN".into(),
            completion: None,
            checks: Vec::new(),
            checks_waiver: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
struct Check {
    name: String,
    detail: Value,
    passed: bool,
}

impl Default for Check {
    fn default() -> Self {
        Self {
            name: "Unnamed check".into(),
            detail: Value::Null,
            passed: false,
        }
    }
}

fn validation_verdict(name: String, value: Validation, path: &Path) -> ScenarioVerdict {
    let mut failed = Vec::new();
    if value.status != "PASS" {
        failed.push(format!("status={}", value.status));
    }
    if value.completion != Some(true) {
        failed.push("completion is not true".into());
    }
    let has_waiver = value.checks_waiver.is_some_and(|waiver| {
        !waiver.is_null() && waiver.as_str().is_none_or(|text| !text.trim().is_empty())
    });
    if value.checks.is_empty() && !has_waiver {
        failed.push("No checks and no checksWaiver".into());
    }
    let mut passed = 0;
    let mut check_items = Vec::with_capacity(value.checks.len());
    for check in &value.checks {
        let detail = if check.detail.is_null() {
            String::new()
        } else {
            check
                .detail
                .as_str()
                .map_or_else(|| check.detail.to_string(), str::to_owned)
        };
        if check.passed {
            passed += 1;
        } else if detail.is_empty() {
            failed.push(check.name.clone());
        } else {
            failed.push(format!("{}: {detail}", check.name));
        }
        check_items.push(ScenarioCheck {
            name: check.name.clone(),
            passed: check.passed,
            detail,
        });
    }
    ScenarioVerdict {
        name,
        passed: failed.is_empty(),
        status: value.status,
        completion: value.completion,
        checks_total: value.checks.len(),
        checks_passed: passed,
        checks: check_items,
        failed_checks: failed,
        json_path: Some(path.into()),
        ..ScenarioVerdict::default()
    }
}

fn file_ext(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn path_matches_scenario(path: &Path, root: &Path, name: &str) -> bool {
    let relative = path.strip_prefix(root).unwrap_or(path);
    relative
        .parent()
        .is_some_and(|parent| parent.iter().any(|part| part == name))
        || relative
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| {
                stem == name
                    || stem
                        .strip_prefix(name)
                        .is_some_and(|tail| tail.starts_with(['-', '_', '.', ' ']))
            })
}

/// Inspect a downloaded headless bundle without following symlinks or executing its contents.
pub fn inspect_headless_dir(out_dir: &Path) -> Option<HeadlessReport> {
    inspect_files(out_dir, &artifact_files(out_dir))
}

pub(super) fn inspect_files(root: &Path, files: &[PathBuf]) -> Option<HeadlessReport> {
    let mut summary_json_path = None;
    let mut summary_pass = true;
    let mut scenarios = BTreeMap::<String, ScenarioVerdict>::new();
    let mut all_screenshots = Vec::new();
    for path in files {
        if path.file_name().is_some_and(|name| name == SUMMARY) {
            summary_json_path.get_or_insert_with(|| path.clone());
            if let Some(summary) = read_json::<Summary>(path) {
                summary_pass &= summary.result == "PASS" && !summary.scenarios.is_empty();
                for row in summary.scenarios {
                    let (checks_passed, checks_total) = row
                        .checks
                        .split_once('/')
                        .and_then(|(passed, total)| {
                            Some((passed.parse::<usize>().ok()?, total.parse::<usize>().ok()?))
                        })
                        .unwrap_or_default();
                    let passed = row.status == "PASS" && checks_passed == checks_total;
                    summary_pass &= passed;
                    let failed_checks = if !passed && !row.detail.is_empty() {
                        vec![row.detail]
                    } else {
                        Vec::new()
                    };
                    scenarios.insert(
                        row.scenario.clone(),
                        ScenarioVerdict {
                            name: row.scenario,
                            passed,
                            status: row.status,
                            checks_total,
                            checks_passed,
                            failed_checks,
                            ..ScenarioVerdict::default()
                        },
                    );
                }
            } else {
                summary_pass = false;
            }
        } else if matches!(file_ext(path).as_str(), "png" | "jpg" | "jpeg" | "webp") {
            all_screenshots.push(path.clone());
        }
    }
    for path in files {
        if file_ext(path) != "json" || path.file_name().is_some_and(|name| name == SUMMARY) {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|name| name.to_str()) else {
            continue;
        };
        let in_validation = path
            .strip_prefix(root)
            .unwrap_or(path)
            .iter()
            .any(|part| part == "validation");
        let value = read_json::<Value>(path);
        let resembles_verdict = value.as_ref().is_some_and(|value| {
            value.get("status").is_some()
                && (value.get("checks").is_some() || value.get("completion").is_some())
        });
        if !in_validation && !scenarios.contains_key(name) && !resembles_verdict {
            continue;
        }
        let mut verdict = match value.and_then(|mut value| {
            if let Some(checks) = value.get_mut("checks").filter(|checks| checks.is_null()) {
                *checks = Value::Array(Vec::new());
            }
            serde_json::from_value::<Validation>(value).ok()
        }) {
            Some(value) => validation_verdict(name.into(), value, path),
            None => ScenarioVerdict {
                name: name.into(),
                status: "INVALID".into(),
                failed_checks: vec!["Invalid validation JSON".into()],
                json_path: Some(path.clone()),
                ..ScenarioVerdict::default()
            },
        };
        if let Some(previous) = scenarios.get(name) {
            verdict.passed &= previous.passed;
            if previous.json_path.is_some() {
                verdict.passed = false;
                verdict
                    .failed_checks
                    .push("Duplicate validation JSON for scenario".into());
            }
            for failure in &previous.failed_checks {
                if !verdict.failed_checks.contains(failure) {
                    verdict.failed_checks.push(failure.clone());
                }
            }
        }
        scenarios.insert(name.into(), verdict);
    }
    if summary_json_path.is_none() && scenarios.is_empty() {
        return None;
    }
    let mut scenarios: Vec<_> = scenarios.into_values().collect();
    for screenshot in &all_screenshots {
        if let Some(best) = scenarios
            .iter_mut()
            .filter(|scenario| path_matches_scenario(screenshot, root, &scenario.name))
            .max_by_key(|scenario| scenario.name.len())
        {
            best.screenshots.push(screenshot.clone());
        }
    }
    if scenarios.len() == 1 && scenarios[0].screenshots.is_empty() && !all_screenshots.is_empty() {
        scenarios[0].screenshots = all_screenshots.clone();
    }
    Some(HeadlessReport {
        overall_pass: summary_pass
            && !scenarios.is_empty()
            && scenarios.iter().all(|scenario| scenario.passed),
        scenarios,
        all_screenshots,
        summary_json_path,
        raw_dir: root.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;

    #[test]
    fn strict_validation_and_screenshot_matching() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::create_dir(root.join("validation"))?;
        fs::create_dir(root.join("screenshots"))?;
        let cases = [
            (
                "shot",
                r#"{"status":"PASS","completion":true,"checks":[{"name":"rendered","passed":true}]}"#,
            ),
            (
                "shot-big",
                r#"{"status":"PASS","completion":true,"checks":[{"name":"pixels","passed":false,"detail":"blank"}]}"#,
            ),
            (
                "vacuous",
                r#"{"status":"PASS","completion":true,"checks":[],"checksWaiver":" "}"#,
            ),
            (
                "waived",
                r#"{"status":"PASS","completion":true,"checks":null,"checksWaiver":"visual only"}"#,
            ),
            (
                "unfinished",
                r#"{"status":"PASS","completion":false,"checks":[{"passed":true}]}"#,
            ),
        ];
        for (name, json) in cases {
            fs::write(root.join("validation").join(format!("{name}.json")), json)?;
        }
        for name in [
            "shot.png",
            "shot-big-front.webp",
            "waived-1.JPG",
            "unrelated.png",
        ] {
            fs::write(root.join("screenshots").join(name), "")?;
        }
        fs::write(
            root.join(SUMMARY),
            r#"{"result":"PASS","scenarios":[{"scenario":"shot","status":"PASS","checks":"1/1"},{"scenario":"shot-big","status":"PASS","checks":"1/1"}]}"#,
        )?;
        let report = inspect_headless_dir(root).unwrap();
        assert!(!report.overall_pass);
        assert_eq!(report.all_screenshots.len(), 4);
        let scenario = |name| {
            report
                .scenarios
                .iter()
                .find(|scenario| scenario.name == name)
                .unwrap()
        };
        assert!(scenario("shot").passed);
        assert_eq!(scenario("shot").screenshots.len(), 1);
        assert_eq!(scenario("shot-big").failed_checks, ["pixels: blank"]);
        assert_eq!(scenario("shot-big").screenshots.len(), 1);
        assert!(!scenario("vacuous").passed);
        assert!(!scenario("unfinished").passed);
        assert!(scenario("waived").passed);
        Ok(())
    }

    #[test]
    fn accepts_runner_summary_without_individual_files_but_not_empty_or_broken_summaries(
    ) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let summary = dir.path().join(SUMMARY);
        assert!(inspect_headless_dir(dir.path()).is_none());
        fs::write(
            &summary,
            r#"{"result":"PASS","scenarios":[{"scenario":"generic","status":"PASS","checks":"0/0"}]}"#,
        )?;
        assert!(inspect_headless_dir(dir.path()).unwrap().overall_pass);
        fs::write(&summary, r#"{"result":"PASS","scenarios":[]}"#)?;
        assert!(!inspect_headless_dir(dir.path()).unwrap().overall_pass);
        fs::write(&summary, "invalid")?;
        assert!(!inspect_headless_dir(dir.path()).unwrap().overall_pass);
        Ok(())
    }
}

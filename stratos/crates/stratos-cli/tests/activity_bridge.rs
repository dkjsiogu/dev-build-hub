#![cfg(target_os = "linux")]

use serde_json::Value;
use std::{
    env, fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cli(root: &Path, project: &Path) -> anyhow::Result<Command> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_stratos"));
    let path = env::join_paths(
        std::iter::once(root.to_path_buf())
            .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default())),
    )?;
    command
        .current_dir(project)
        .env("PATH", path)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("STRATOS_HUB_ROOT", root.join("hub"))
        .env("STRATOS_TEST_DIR", root)
        .env("GH_TOKEN", "fake-cli-token");
    Ok(command)
}

fn run_json(command: &mut Command) -> anyhow::Result<Value> {
    let output = command.output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn cli_auto_registers_projects_and_persists_scrubbed_live_and_final_activity() -> anyhow::Result<()>
{
    let root = env::temp_dir().join(format!(
        "stratos-cli-bridge-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    fs::create_dir(&root)?;
    let _scratch = Scratch(root.clone());
    let hub = root.join("hub");
    fs::create_dir_all(hub.join("tools"))?;
    fs::create_dir_all(hub.join(".github/workflows"))?;
    fs::write(hub.join("tools/onboard.sh"), "")?;
    fs::write(hub.join(".github/workflows/reusable-build.yml"), "")?;
    let project = root.join("example");
    fs::create_dir(&project)?;
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(&project)
        .status()?
        .success());
    assert!(Command::new("git")
        .args([
            "remote",
            "add",
            "origin",
            "https://github.com/example/fixture.git"
        ])
        .current_dir(&project)
        .status()?
        .success());
    let gh = root.join("gh");
    fs::write(
        &gh,
        r#"#!/bin/bash
set -eu
case "$1 $2" in
    'api --hostname')
        case "$4" in
            user) echo 'example' ;;
            */actions/runs/42/artifacts*)
                printf '{"artifacts":[{"name":"build-log","size_in_bytes":12345,"expired":%s}]}\n' "${MOCK_EXPIRED:-false}" ;;
            */actions/jobs/7/logs)
                if [[ ${MOCK_JOB_LOG:-} = yes ]]; then
                    printf '使用本地磁盘 sccache\nCache hits 9\nCache misses 1\n'
                else
                    exit 1
                fi ;;
            *) exit 1 ;;
        esac ;;
    'run list')
        if [[ "$*" = *' --status completed' ]]; then
            echo '[{"databaseId":42,"workflowName":"Example CI","headBranch":"main","status":"completed","conclusion":"success"}]'
        else
            echo '[]'
        fi ;;
    'workflow run') echo 'https://github.com/example/fixture/actions/runs/42' ;;
    'run view')
        if [[ "$*" = *' --log' ]]; then
            echo 'results-receiver: unexpected EOF' >&2
            exit 1
        fi
        status=completed; conclusion=success
        if [[ ${MOCK_WATCH:-} = yes && ! -f "$STRATOS_TEST_DIR/watched" ]]; then
            touch "$STRATOS_TEST_DIR/watched"
            status=in_progress; conclusion=''
        fi
        printf '{"databaseId":42,"workflowName":"Example CI","headBranch":"main","url":"https://github.com/example/fixture/actions/runs/42","status":"%s","conclusion":"%s","jobs":[{"databaseId":7,"name":"Build","steps":[{"name":"Build fake-cli-token","number":1,"status":"%s"}]}]}\n' "$status" "$conclusion" "$status" ;;
    'run download')
        [[ ${MOCK_WATCH:-} = yes || ${MOCK_PULL:-} = yes || ${8:-} = '--name=build-log' ]]
        printf '{"sccacheMode":"r2","cacheHits":45,"cacheMisses":0,"cacheHitRatePct":100.0}' > "$7/hub-cpp-stats.json"
        [[ ${MOCK_PULL_FAIL:-} != yes ]] || exit 1
        printf 'artifact log\n' > "$7/hub-cpp.log" ;;
    *) exit 1 ;;
esac
"#,
    )?;
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700))?;

    let status = run_json(cli(&root, &project)?.args(["status", "--offline", "--json"]))?;
    assert_eq!(status["git"]["remote_slug"], "example/fixture");
    let config: Value =
        serde_json::from_slice(&fs::read(root.join("config/stratos/config.json"))?)?;
    assert_eq!(
        config["projects"][0]["path"],
        project.canonicalize()?.to_string_lossy().as_ref()
    );

    let logs = run_json(
        cli(&root, &project)?
            .env("MOCK_JOB_LOG", "yes")
            .args(["logs", "--run-id", "42", "--json"]),
    )?;
    assert_eq!(logs["artifacts"][0]["size_bytes"], 12345);
    assert_eq!(logs["jobs"][0]["steps"][0]["number"], 1);
    assert_eq!(logs["extracted_cache"]["summary_label"], "Local 90.0%");

    let logs = run_json(cli(&root, &project)?.args(["logs", "--run-id", "42", "--json"]))?;
    assert_eq!(logs["log_lines"][0], "artifact log");
    assert_eq!(
        logs["extracted_cache"]["summary_label"],
        "R2 100.0% (45/45)"
    );

    let metadata_only = run_json(
        cli(&root, &project)?
            .env("MOCK_EXPIRED", "true")
            .args(["logs", "--run-id", "42", "--json"]),
    )?;
    assert_eq!(metadata_only["summary"]["id"], 42);
    assert_eq!(metadata_only["jobs"][0]["steps"][0]["number"], 1);
    assert_eq!(metadata_only["artifacts"][0]["expired"], true);
    assert_eq!(metadata_only["log_lines"], serde_json::json!([]));
    assert!(metadata_only["extracted_cache"].is_null());

    let child = cli(&root, &project)?
        .env("MOCK_WATCH", "yes")
        .args([
            "run",
            "--workflow",
            "example.yml",
            "--ref",
            "main",
            "--watch",
            "--pull",
        ])
        .arg(root.join("pull"))
        .arg("--json")
        .stdout(Stdio::piped())
        .spawn()?;
    let ops = root.join("cache/stratos/agent-ops.json");
    let deadline = Instant::now() + Duration::from_secs(8);
    let live = loop {
        match fs::read(&ops) {
            Ok(bytes) => {
                let ops: Value = serde_json::from_slice(&bytes)?;
                if ops[0]["step"] == "Build [REDACTED]" {
                    break Some(ops);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if Instant::now() >= deadline {
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let output = child.wait_with_output()?;
    assert!(output.status.success());
    let live = live.expect("watch should publish the current step while the run is in progress");
    assert_eq!(live[0]["run_id"], 42);
    assert_eq!(
        live[0]["run_url"],
        "https://github.com/example/fixture/actions/runs/42"
    );
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["cache_metric"]["summary_label"], "R2 100.0% (45/45)");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(ops)?)?,
        serde_json::json!([])
    );
    let history = fs::read_to_string(root.join("cache/stratos/agent-events.jsonl"))?;
    let final_event: Value = serde_json::from_str(history.lines().last().unwrap())?;
    assert_eq!(final_event["command"], "run");
    assert_eq!(final_event["phase"], "Success");
    assert_eq!(final_event["cache_summary"], "R2 100.0% (45/45)");
    assert!(!history.contains("fake-cli-token"));

    let index_path = root.join("cache/stratos/artifact-index.json");
    let dispatched: Value = serde_json::from_slice(&fs::read(&index_path)?)?;
    assert_eq!(dispatched[0]["workflow"], "example.yml");
    assert_eq!(dispatched[0]["branch"], "main");
    assert_eq!(
        dispatched[0]["root_dir"],
        root.join("pull").to_string_lossy().as_ref()
    );
    assert_eq!(dispatched[0]["cache_metric"]["hits"], 45);

    let failed = cli(&root, &project)?
        .env("MOCK_PULL", "yes")
        .env("MOCK_PULL_FAIL", "yes")
        .args(["pull", "--json"])
        .output()?;
    assert!(!failed.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&index_path)?)?,
        dispatched
    );

    let pulled = run_json(
        cli(&root, &project)?
            .env("MOCK_PULL", "yes")
            .args(["pull", "--json"]),
    )?;
    let vault = PathBuf::from(pulled["out_dir"].as_str().unwrap());
    assert!(vault.starts_with(root.join("cache/stratos/artifacts")));
    assert_eq!(vault.file_name().unwrap(), "run-42");
    assert!(vault.join("hub-cpp-stats.json").is_file());
    assert!(!project.join("stratos-artifacts").exists());
    let indexed: Value = serde_json::from_slice(&fs::read(&index_path)?)?;
    assert_eq!(indexed.as_array().unwrap().len(), 1);
    assert_eq!(indexed[0]["id"], dispatched[0]["id"]);
    assert_eq!(indexed[0]["root_dir"], pulled["out_dir"]);
    assert_eq!(indexed[0]["source"], "cli");

    let events = root.join("cache/stratos/agent-events.jsonl");
    let history = fs::read(&events)?;
    let all = run_json(cli(&root, &project)?.args(["artifacts", "list", "--all", "--json"]))?;
    assert_eq!(all, indexed);
    assert_eq!(indexed[0]["files"], serde_json::json!([]));
    let full = run_json(
        cli(&root, &project)?.args(["artifacts", "list", "--all", "--full", "--json"]),
    )?;
    assert_eq!(full[0]["files"].as_array().unwrap().len(), 2);
    let selected =
        run_json(cli(&root, &project)?.args(["artifacts", "show", "--run-id", "42", "--json"]))?;
    assert_eq!(selected, full[0]);
    assert_eq!(selected["id"], indexed[0]["id"]);
    assert_eq!(selected["workflow"], "Example CI");
    assert_eq!(selected["repo_slug"], "example/fixture");
    let preview = run_json(
        cli(&root, &project)?
            .args(["artifacts", "read", "--json"])
            .arg(vault.join("hub-cpp-stats.json")),
    )?;
    assert_eq!(preview["is_pretty_json"], true);
    assert_eq!(preview["kind"], "ReportJson");
    assert_eq!(fs::read(events)?, history);
    // Idempotent managed-vault pull returns cached result even when download fails, while --force re-downloads.
    let idempotent = run_json(
        cli(&root, &project)?
            .env("MOCK_PULL", "yes")
            .env("MOCK_PULL_FAIL", "yes")
            .args(["pull", "--json"]),
    )?;
    assert_eq!(idempotent["out_dir"], pulled["out_dir"]);
    assert_eq!(idempotent["files"].as_array().unwrap().len(), 2);
    let forced_fail = cli(&root, &project)?
        .env("MOCK_PULL", "yes")
        .env("MOCK_PULL_FAIL", "yes")
        .args(["pull", "--force", "--json"])
        .output()?;
    assert!(!forced_fail.status.success());
    // Original vault files must remain intact after failed --force staging download.
    assert!(vault.join("hub-cpp-stats.json").is_file());
    let forced_ok = run_json(
        cli(&root, &project)?
            .env("MOCK_PULL", "yes")
            .args(["pull", "--force", "--json"]),
    )?;
    assert_eq!(forced_ok["out_dir"], pulled["out_dir"]);
    let indexed: Value = serde_json::from_slice(&fs::read(&index_path)?)?;
    assert_eq!(indexed.as_array().unwrap().len(), 1);
    assert_eq!(indexed[0]["files"], serde_json::json!([]));

    let manual_project = root.join("manual-project");
    let manual = root.join("manual-artifacts");
    fs::create_dir(&manual_project)?;
    fs::create_dir(&manual)?;
    fs::write(manual_project.join("Cargo.toml"), "")?;
    fs::write(
        manual_project.join(".env.local"),
        "CACHE_TOKEN=fixture-manual-token\n",
    )?;
    fs::write(
        manual.join("readme.txt"),
        "report: fake-cli-token fixture-manual-token\n",
    )?;
    let registered = run_json(
        cli(&root, &manual_project)?
            .args([
                "artifacts",
                "register",
                "--workflow",
                "manual.yml",
                "--json",
                "--path",
            ])
            .arg(&manual),
    )?;
    assert_eq!(registered["source"], "register");
    assert_eq!(registered["total_files"], 1);
    assert_eq!(registered["workflow"], "manual.yml");
    let settings: Value =
        serde_json::from_slice(&fs::read(root.join("config/stratos/config.json"))?)?;
    assert!(settings["projects"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["path"] == manual_project.to_string_lossy().as_ref()));
    let latest = run_json(cli(&root, &manual_project)?.args(["artifacts", "show", "--json"]))?;
    assert_eq!(latest, registered);
    let preview = run_json(
        cli(&root, &project)?
            .args(["artifacts", "read", "--json"])
            .arg(manual.join("readme.txt")),
    )?;
    assert_eq!(preview["content"], "report: [REDACTED] [REDACTED]\n");
    let nested = project.join("nested");
    fs::create_dir(&nested)?;
    let local = run_json(cli(&root, &nested)?.args(["artifacts", "list", "--json"]))?;
    assert_eq!(local, indexed);
    let filtered_summary = run_json(
        cli(&root, &root)?
            .args(["artifacts", "list", "--json", "--dir"])
            .arg(&manual_project),
    )?;
    assert_eq!(filtered_summary[0]["id"], registered["id"]);
    assert_eq!(filtered_summary[0]["files"], serde_json::json!([]));
    let filtered = run_json(
        cli(&root, &root)?
            .args(["artifacts", "list", "--full", "--json", "--dir"])
            .arg(&manual_project),
    )?;
    assert_eq!(filtered, serde_json::json!([registered]));
    let outside = run_json(cli(&root, &root)?.args(["artifacts", "list", "--json"]))?;
    assert_eq!(outside.as_array().unwrap().len(), 2);

    fs::rename(&manual, root.join("moved-artifacts"))?;
    let stale = run_json(cli(&root, &manual_project)?.args(["artifacts", "show", "--json"]))?;
    assert_eq!(stale["exists"], false);
    let pruned = run_json(cli(&root, &root)?.args(["artifacts", "prune", "--json"]))?;
    assert_eq!(pruned["removed"], 1);
    assert!(root.join("moved-artifacts/readme.txt").is_file());
    assert!(vault.join("hub-cpp-stats.json").is_file());
    Ok(())
}

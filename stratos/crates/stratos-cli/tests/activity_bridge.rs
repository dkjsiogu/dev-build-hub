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
    'run list') echo '[]' ;;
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
        [[ ${MOCK_WATCH:-} = yes || ${8:-} = '--name=build-log' ]]
        printf '{"sccacheMode":"r2","cacheHits":45,"cacheMisses":0,"cacheHitRatePct":100.0}' > "$7/hub-cpp-stats.json"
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
    Ok(())
}

//! Local, best-effort activity bridge shared by CLI and desktop clients.

use crate::{
    config, detect,
    secrets::{redaction_values, sanitize_env, EnvValues},
};
use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::LazyLock,
};

const OPS_FILE: &str = "agent-ops.json";
const EVENTS_FILE: &str = "agent-events.jsonl";
const EVENT_LIMIT: usize = 150;
const EVENT_BYTES: usize = 49_999;
const OP_TTL: TimeDelta = TimeDelta::hours(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentOpPhase {
    Running,
    Success,
    Failure,
    Info,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActiveAgentOp {
    pub op_id: String,
    pub pid: u32,
    pub project_name: String,
    pub project_path: PathBuf,
    pub repo_slug: Option<String>,
    pub command: String,
    pub workflow: Option<String>,
    pub branch: Option<String>,
    pub run_id: Option<u64>,
    pub run_url: Option<String>,
    pub phase: AgentOpPhase,
    pub step: Option<String>,
    pub cache_summary: Option<String>,
    pub detail: String,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentEvent {
    pub id: String,
    pub timestamp: DateTime<Utc>,
    pub project_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_slug: Option<String>,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_url: Option<String>,
    pub phase: AgentOpPhase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_summary: Option<String>,
    pub detail: String,
}

pub fn ops_path() -> Result<PathBuf> {
    Ok(config::cache_dir()?.join(OPS_FILE))
}

pub fn events_path() -> Result<PathBuf> {
    Ok(config::cache_dir()?.join(EVENTS_FILE))
}

pub fn read_active_ops() -> Vec<ActiveAgentOp> {
    with_store(|store| store.read_active_ops()).unwrap_or_default()
}

/// Return the newest recorded events first.
pub fn read_recent_events(limit: usize) -> Vec<AgentEvent> {
    with_store(|store| store.read_recent_events(limit)).unwrap_or_default()
}

pub fn upsert_active_op(op: ActiveAgentOp) {
    let _ = with_store(|store| store.upsert_active_op(op));
}

pub fn finish_active_op(op_id: &str, event: AgentEvent) {
    let _ = with_store(|store| store.finish_active_op(op_id, event));
}

pub fn remove_active_op(op_id: &str) {
    let _ = with_store(|store| store.remove_active_op(op_id));
}

pub fn prune_stale_ops() {
    let _ = with_store(|store| {
        let mut ops = store.ops();
        if prune(&mut ops) {
            if let Ok(_lock) = store.lock() {
                let mut ops = store.ops();
                if prune(&mut ops) {
                    let _ = config::write_json_atomic_fast(&store.dir.join(OPS_FILE), &ops);
                }
            }
        }
    });
}

pub fn record_event(event: AgentEvent) {
    let _ = with_store(|store| store.record_event(event));
}

/// Use the Git root, or the closest build directory for a project without Git.
pub fn project_root(project_dir: &Path) -> Option<PathBuf> {
    let dir = project_dir.canonicalize().ok()?;
    if !dir.is_dir() {
        return None;
    }
    let root = detect::find_project_root(&dir);
    if config::is_git_root(&root) {
        return Some(root);
    }
    dir.ancestors()
        .find(|path| config::has_build_marker(path))
        .map(Path::to_path_buf)
}

pub fn touch_project_in_pool(project_dir: &Path) {
    if let Ok(path) = config::config_path() {
        let _ = touch_project(&path, project_dir, &CREDENTIALS);
    }
}

fn touch_project(path: &Path, project_dir: &Path, values: &EnvValues) -> Result<()> {
    let Some(root) = project_root(project_dir) else {
        return Ok(());
    };
    let Some(text) = root.to_str() else {
        return Ok(());
    };
    if sanitize_env(text, values) != text {
        return Ok(());
    }
    config::edit_config_at(path, |settings| {
        if settings
            .ignored_projects
            .iter()
            .any(|ignored| config::same_path(ignored, &root))
        {
            return Ok(false);
        }
        config::add_project(settings, &root, None)
    })
}

static CREDENTIALS: LazyLock<EnvValues> = LazyLock::new(|| {
    let settings = config::load_config().unwrap_or_default();
    redaction_values(config::discover_hub_root(&settings).as_deref())
});

fn with_store<T>(operation: impl FnOnce(ActivityStore<'_>) -> T) -> Result<T> {
    Ok(operation(ActivityStore {
        dir: &config::cache_dir()?,
        values: &CREDENTIALS,
    }))
}

struct ActivityStore<'a> {
    dir: &'a Path,
    values: &'a EnvValues,
}

impl ActivityStore<'_> {
    fn lock(&self) -> io::Result<fs::File> {
        config::lock_file(&self.dir.join("agent-activity.lock"))
    }

    fn ops(&self) -> Vec<ActiveAgentOp> {
        fs::read(self.dir.join(OPS_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn read_active_ops(&self) -> Vec<ActiveAgentOp> {
        let mut ops = self.ops();
        if prune(&mut ops) {
            if let Ok(_lock) = self.lock() {
                ops = self.ops();
                if prune(&mut ops) {
                    let _ = config::write_json_atomic_fast(&self.dir.join(OPS_FILE), &ops);
                }
            }
        }
        ops
    }

    fn read_recent_events(&self, limit: usize) -> Vec<AgentEvent> {
        fs::read(self.dir.join(EVENTS_FILE))
            .unwrap_or_default()
            .rsplit(|byte| *byte == b'\n')
            .filter_map(|line| serde_json::from_slice(line).ok())
            .take(limit.min(EVENT_LIMIT))
            .collect()
    }

    fn upsert_active_op(&self, mut op: ActiveAgentOp) -> Result<()> {
        self.sanitize_strings(
            [
                &mut op.op_id,
                &mut op.project_name,
                &mut op.command,
                &mut op.detail,
            ]
            .into_iter()
            .chain(
                [
                    &mut op.repo_slug,
                    &mut op.workflow,
                    &mut op.branch,
                    &mut op.run_url,
                    &mut op.step,
                    &mut op.cache_summary,
                ]
                .into_iter()
                .filter_map(Option::as_mut),
            ),
        );
        self.sanitize_path(&mut op.project_path);
        let _lock = self.lock()?;
        let mut ops = self.ops();
        prune(&mut ops);
        ops.retain(|active| active.op_id != op.op_id);
        ops.push(op);
        config::write_json_atomic_fast(&self.dir.join(OPS_FILE), &ops)
    }

    fn finish_active_op(&self, op_id: &str, event: AgentEvent) -> Result<()> {
        let id = self.sanitize(op_id);
        let event = self.encode_event(event)?;
        let _lock = self.lock()?;
        let mut ops = self.ops();
        let previous = ops.len();
        prune(&mut ops);
        ops.retain(|op| op.op_id != id);
        let removed = if ops.len() != previous {
            config::write_json_atomic_fast(&self.dir.join(OPS_FILE), &ops)
        } else {
            Ok(())
        };
        self.append_event(&event)?;
        removed
    }

    fn remove_active_op(&self, op_id: &str) -> Result<()> {
        let id = self.sanitize(op_id);
        let _lock = self.lock()?;
        let mut ops = self.ops();
        let previous = ops.len();
        prune(&mut ops);
        ops.retain(|op| op.op_id != id);
        if ops.len() != previous {
            config::write_json_atomic_fast(&self.dir.join(OPS_FILE), &ops)
        } else {
            Ok(())
        }
    }

    fn record_event(&self, event: AgentEvent) -> Result<()> {
        let event = self.encode_event(event)?;
        let _lock = self.lock()?;
        let mut ops = self.ops();
        if prune(&mut ops) {
            let _ = config::write_json_atomic_fast(&self.dir.join(OPS_FILE), &ops);
        }
        self.append_event(&event)
    }

    fn encode_event(&self, mut event: AgentEvent) -> Result<Vec<u8>> {
        self.sanitize_strings(
            [
                &mut event.id,
                &mut event.project_name,
                &mut event.command,
                &mut event.detail,
            ]
            .into_iter()
            .chain(
                [
                    &mut event.repo_slug,
                    &mut event.workflow,
                    &mut event.branch,
                    &mut event.run_url,
                    &mut event.cache_summary,
                ]
                .into_iter()
                .filter_map(Option::as_mut),
            ),
        );
        if let Some(path) = event.project_path.as_mut() {
            self.sanitize_path(path);
        }
        Ok(serde_json::to_vec(&event)?)
    }

    fn sanitize_strings<'a>(&self, fields: impl Iterator<Item = &'a mut String>) {
        for field in fields {
            *field = self.sanitize(field);
        }
    }

    fn sanitize(&self, text: &str) -> String {
        let mut text = sanitize_env(text, self.values);
        text.retain(|character| !character.is_control());
        text.truncate(text.floor_char_boundary(512));
        text
    }

    fn sanitize_path(&self, path: &mut PathBuf) {
        *path = PathBuf::from(sanitize_env(&path.to_string_lossy(), self.values));
    }

    fn append_event(&self, event: &[u8]) -> Result<()> {
        if event.len() >= EVENT_BYTES {
            return Ok(());
        }
        let path = self.dir.join(EVENTS_FILE);
        let existing = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        let mut available = EVENT_BYTES - event.len() - 1;
        let kept: Vec<_> = existing
            .rsplit(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .take(EVENT_LIMIT - 1)
            .scan((), |(), line| {
                available = available.checked_sub(line.len() + 1)?;
                Some(line)
            })
            .collect();
        let mut bytes = Vec::new();
        for line in kept.into_iter().rev().chain(std::iter::once(event)) {
            bytes.extend_from_slice(line);
            bytes.push(b'\n');
        }
        Ok(config::write_atomic_fast(&path, &bytes)?)
    }
}

fn prune(ops: &mut Vec<ActiveAgentOp>) -> bool {
    let cutoff = Utc::now() - OP_TTL;
    let previous = ops.len();
    ops.retain(|op| op.updated_at >= cutoff && pid_alive(op.pid));
    ops.len() != previous
}

fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let proc_dir = Path::new("/proc").join(pid.to_string());
        let Ok(comm) = fs::read_to_string(proc_dir.join("comm")) else {
            return false;
        };
        if !comm.trim_end().starts_with("stratos") {
            return false;
        }
        let Ok(stat) = fs::read_to_string(proc_dir.join("stat")) else {
            return false;
        };
        stat.rsplit_once(") ")
            .and_then(|(_, rest)| rest.chars().next())
            .is_some_and(|state| state != 'Z')
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::SecretValue;

    fn active(id: &str) -> ActiveAgentOp {
        let now = Utc::now();
        ActiveAgentOp {
            op_id: id.into(),
            pid: std::process::id(),
            project_name: "example".into(),
            project_path: "project".into(),
            repo_slug: None,
            command: "run".into(),
            workflow: None,
            branch: None,
            run_id: None,
            run_url: None,
            phase: AgentOpPhase::Running,
            step: None,
            cache_summary: None,
            detail: "dispatching".into(),
            started_at: now,
            updated_at: now,
        }
    }

    fn event(id: &str) -> AgentEvent {
        AgentEvent {
            id: id.into(),
            timestamp: Utc::now(),
            project_name: "example".into(),
            project_path: None,
            repo_slug: None,
            command: "run".into(),
            workflow: None,
            branch: None,
            run_id: None,
            run_url: None,
            phase: AgentOpPhase::Success,
            duration_secs: Some(4),
            cache_summary: None,
            detail: "finished".into(),
        }
    }

    #[test]
    fn active_ops_update_prune_and_finish_without_persisting_secrets() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let values = EnvValues::from([(
            "CACHE_TOKEN".into(),
            SecretValue::new("hub:fake-activity-token"),
        )]);
        let store = ActivityStore {
            dir: temp.path(),
            values: &values,
        };
        let mut op = active("one");
        store.upsert_active_op(op.clone())?;
        op.run_id = Some(42);
        op.step = Some("fake-activity-token".into());
        op.project_path = "test/fake-activity-token/example".into();
        store.upsert_active_op(op.clone())?;
        let mut dead = active("dead");
        dead.pid = u32::MAX;
        let mut stale = active("stale");
        stale.updated_at -= TimeDelta::hours(3);
        store.upsert_active_op(active("other"))?;
        let file = temp.path().join(OPS_FILE);
        let mut ops = store.ops();
        #[cfg(target_os = "linux")]
        ops.push(dead);
        #[cfg(not(target_os = "linux"))]
        drop(dead);
        ops.push(stale);
        config::write_json_atomic(&file, &ops)?;
        let ops = store.read_active_ops();
        assert_eq!(ops.len(), 2);
        assert_eq!(store.ops().len(), 2);
        #[cfg(target_os = "linux")]
        {
            // Non-stratos live PID (PID 1) must be treated as dead to defeat PID reuse.
            assert!(!pid_alive(1));
            assert!(pid_alive(std::process::id()));
        }
        let running = ops.iter().find(|op| op.op_id == "one").unwrap();
        assert_eq!(running.run_id, Some(42));
        assert_eq!(running.step.as_deref(), Some("[REDACTED]"));
        assert!(!fs::read_to_string(&file)?.contains("fake-activity-token"));
        let mut done = event("one");
        done.branch = Some("fake-activity-token".into());
        done.detail = "workflow hub:fake-activity-token".into();
        done.cache_summary = Some("R2 100.0% (45/45)".into());
        store.finish_active_op("one", done)?;
        assert_eq!(store.read_active_ops()[0].op_id, "other");
        let events = store.read_recent_events(3);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].phase, AgentOpPhase::Success);
        assert_eq!(
            events[0].cache_summary.as_deref(),
            Some("R2 100.0% (45/45)")
        );
        assert_eq!(events[0].detail, "workflow [REDACTED]");
        assert!(!fs::read_to_string(temp.path().join(EVENTS_FILE))?.contains("fake-activity-token"));
        // Verify remove_active_op removes without appending an event, and record_event prunes dead ops.
        let before_events = store.read_recent_events(10).len();
        store.remove_active_op("other")?;
        assert!(store.read_active_ops().is_empty());
        assert_eq!(store.read_recent_events(10).len(), before_events);
        #[cfg(target_os = "linux")]
        {
            let mut reused = active("reused");
            reused.pid = 1;
            config::write_json_atomic_fast(&file, &[reused])?;
            store.record_event(event("prune-trigger"))?;
            assert!(store.ops().is_empty());
        }
        Ok(())
    }

    #[test]
    fn event_history_is_bounded_by_count_and_bytes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let values = EnvValues::new();
        let store = ActivityStore {
            dir: temp.path(),
            values: &values,
        };
        for index in 0..160 {
            store.record_event(event(&index.to_string()))?;
        }
        let events = store.read_recent_events(200);
        assert_eq!(events.len(), 150);
        assert_eq!(events.first().unwrap().id, "159");
        assert_eq!(events.last().unwrap().id, "10");
        assert_eq!(store.read_recent_events(1)[0].id, "159");
        for index in 0..110 {
            let mut long = event(&index.to_string());
            long.detail = "中文".repeat(200);
            store.record_event(long)?;
        }
        assert_eq!(store.read_recent_events(1)[0].id, "109");
        assert!(fs::metadata(temp.path().join(EVENTS_FILE))?.len() < 50_000);
        Ok(())
    }

    #[test]
    fn concurrent_writers_keep_each_others_ops_and_events() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let values = EnvValues::new();
        let store = ActivityStore {
            dir: temp.path(),
            values: &values,
        };
        std::thread::scope(|scope| {
            for index in 0..12 {
                let store = &store;
                scope.spawn(move || {
                    let id = index.to_string();
                    store.upsert_active_op(active(&id)).unwrap();
                    store.record_event(event(&id)).unwrap();
                });
            }
        });
        assert_eq!(store.read_active_ops().len(), 12);
        assert_eq!(store.read_recent_events(12).len(), 12);
        Ok(())
    }

    #[test]
    fn pool_auto_registration_uses_git_root_and_skips_ignored_projects() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("config.json");
        let tracked = temp.path().join("tracked");
        let ignored = temp.path().join("ignored");
        let invalid = temp.path().join("invalid");
        for root in [&tracked, &ignored] {
            fs::create_dir_all(root.join(".git"))?;
            fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n")?;
            fs::create_dir_all(root.join("nested/build"))?;
        }
        fs::create_dir(&invalid)?;
        let mut settings = crate::model::StratosConfig::default();
        config::ignore_project(&mut settings, &ignored);
        config::write_json_atomic(&path, &settings)?;
        let values = EnvValues::new();
        touch_project(&path, &ignored.join("nested/build"), &values)?;
        touch_project(&path, &tracked.join("nested/build"), &values)?;
        touch_project(&path, &tracked, &values)?;
        touch_project(&path, &invalid, &values)?;
        let saved: crate::model::StratosConfig = serde_json::from_slice(&fs::read(path)?)?;
        assert_eq!(saved.projects.len(), 1);
        assert_eq!(saved.projects[0].path, tracked.canonicalize()?);
        assert_eq!(saved.ignored_projects, [ignored.canonicalize()?]);
        Ok(())
    }
}

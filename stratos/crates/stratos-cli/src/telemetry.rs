use crate::{Action, ArtifactsAction};
use chrono::Utc;
use std::path::Path;
use stratos_core::{
    activity::{self, ActiveAgentOp, AgentEvent, AgentOpPhase},
    model::{DispatchResult, RunDetail, RunStatus, RunSummary},
};

pub(crate) struct Invocation {
    op: Option<ActiveAgentOp>,
    active: bool,
    info: bool,
    finished: bool,
}

impl Drop for Invocation {
    fn drop(&mut self) {
        if !self.finished && self.active {
            if let Some(op) = &self.op {
                activity::remove_active_op(&op.op_id);
            }
        }
    }
}

impl Invocation {
    pub(crate) fn start(action: &Action) -> Self {
        let (command, dir, active, info) = match action {
            Action::Status { project, all, .. } => {
                ("status", (!all).then(|| project.dir()), false, true)
            }
            Action::Onboard {
                project, dry_run, ..
            } => ("onboard", Some(project.dir()), false, *dry_run),
            Action::Run { remote, .. } => ("run", Some(remote.project.dir()), true, false),
            Action::Release { remote } => ("release", Some(remote.project.dir()), true, false),
            Action::Headless { remote, .. } => {
                ("headless", Some(remote.project.dir()), true, false)
            }
            Action::Pull { project, .. } => ("pull", Some(project.dir()), false, false),
            Action::Artifacts {
                command: ArtifactsAction::Register { project, .. },
            } => ("artifacts register", Some(project.dir()), false, false),
            Action::Logs { project, .. } => ("logs", Some(project.dir()), false, true),
            Action::R2 { .. } => ("r2", None, false, true),
            _ => {
                return Self {
                    op: None,
                    active: false,
                    info: false,
                    finished: true,
                }
            }
        };
        let project_path =
            dir.and_then(|dir| activity::project_root(dir).or_else(|| dir.canonicalize().ok()));
        if let Some(root) = &project_path {
            activity::touch_project_in_pool(root);
        }
        let project_name = project_path
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| {
                match command {
                    "r2" => "R2",
                    _ if dir.is_none() => "项目池",
                    _ => "项目",
                }
                .into()
            });
        let now = Utc::now();
        let pid = std::process::id();
        let mut op = ActiveAgentOp {
            op_id: format!(
                "{pid}-{}",
                now.timestamp_nanos_opt()
                    .unwrap_or_else(|| now.timestamp_millis())
            ),
            pid,
            project_name,
            project_path: project_path.unwrap_or_default(),
            repo_slug: None,
            command: command.into(),
            workflow: None,
            branch: None,
            run_id: None,
            run_url: None,
            phase: AgentOpPhase::Running,
            step: None,
            cache_summary: None,
            detail: if active {
                "正在触发工作流".into()
            } else {
                String::new()
            },
            started_at: now,
            updated_at: now,
        };
        match action {
            Action::Run {
                remote, workflow, ..
            } => {
                op.branch = remote.ref_branch.clone();
                op.workflow = workflow.clone();
            }
            Action::Release { remote } | Action::Headless { remote, .. } => {
                op.branch = remote.ref_branch.clone();
            }
            Action::Pull { run_id, .. } | Action::Logs { run_id, .. } => op.run_id = *run_id,
            Action::Artifacts {
                command:
                    ArtifactsAction::Register {
                        run_id, workflow, ..
                    },
            } => {
                op.run_id = *run_id;
                op.workflow = workflow.clone();
            }
            _ => {}
        }
        if active {
            activity::upsert_active_op(op.clone());
        } else {
            activity::prune_stale_ops();
        }
        Self {
            op: Some(op),
            active,
            info,
            finished: false,
        }
    }

    pub(crate) fn update(&mut self, update: impl FnOnce(&mut ActiveAgentOp)) {
        if let Some(op) = &mut self.op {
            update(op);
        }
    }

    pub(crate) fn progress(&mut self, detail: &RunDetail) {
        self.update(|op| {
            update_run(op, &detail.summary);
            op.step = detail
                .jobs
                .iter()
                .flat_map(|job| &job.steps)
                .find(|step| step.status == RunStatus::InProgress)
                .map(|step| step.name.clone());
            op.detail = format!("工作流 #{} · {}", detail.summary.id, detail.summary.status);
            op.updated_at = Utc::now();
            activity::upsert_active_op(op.clone());
        });
    }

    pub(crate) fn dispatch_result(&mut self, result: &DispatchResult) {
        self.update(|op| {
            op.repo_slug = Some(result.repo_slug.clone());
            op.workflow = Some(result.workflow.clone());
            op.branch = Some(result.ref_branch.clone());
            op.run_id = result.run_id;
            op.run_url = result.run_url.clone();
            op.cache_summary = result
                .cache_metric
                .as_ref()
                .map(|metric| metric.summary_label.clone());
            op.detail = result.run_id.map_or_else(
                || "已触发工作流，尚无运行编号".into(),
                |id| format!("工作流 #{id} · {}", result.status),
            );
        });
    }

    pub(crate) fn cancel(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.active {
            if let Some(op) = &self.op {
                activity::remove_active_op(&op.op_id);
            }
        }
    }

    pub(crate) fn finish(mut self, success: bool) {
        self.finished = true;
        let Some(op) = self.op.take() else { return };
        let now = Utc::now();
        let phase = if !success {
            AgentOpPhase::Failure
        } else if self.info {
            AgentOpPhase::Info
        } else {
            AgentOpPhase::Success
        };
        let detail = match (
            success,
            op.detail.is_empty() || op.detail == "正在触发工作流",
        ) {
            (true, true) => "已完成".into(),
            (false, true) => "命令未成功完成".into(),
            (true, false) => op.detail,
            (false, false) => format!("{} · 命令未成功完成", op.detail),
        };
        let event = AgentEvent {
            id: op.op_id.clone(),
            timestamp: now,
            project_name: op.project_name,
            project_path: (!op.project_path.as_os_str().is_empty()).then_some(op.project_path),
            repo_slug: op.repo_slug,
            command: op.command,
            workflow: op.workflow,
            branch: op.branch,
            run_id: op.run_id,
            run_url: op.run_url,
            phase,
            duration_secs: Some((now - op.started_at).num_seconds().max(0) as u64),
            cache_summary: op.cache_summary,
            detail,
        };
        if self.active {
            activity::finish_active_op(&op.op_id, event);
        } else {
            activity::record_event(event);
        }
    }
}

pub(crate) fn update_run(op: &mut ActiveAgentOp, run: &RunSummary) {
    op.run_id = Some(run.id);
    if !run.url.is_empty() {
        if let Some((slug, _)) = run
            .url
            .strip_prefix("https://github.com/")
            .and_then(|url| url.split_once("/actions/runs/"))
        {
            op.repo_slug = Some(slug.into());
        }
        op.run_url = Some(run.url.clone());
    }
    if !run.workflow_name.is_empty() {
        op.workflow = Some(run.workflow_name.clone());
    }
    if !run.branch.is_empty() {
        op.branch = Some(run.branch.clone());
    }
    op.cache_summary = run
        .cache_metric
        .as_ref()
        .map(|metric| metric.summary_label.clone());
}

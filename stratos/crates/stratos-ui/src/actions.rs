use crate::theme::ThemeMode;
use std::path::PathBuf;
use stratos_core::model::{DispatchRequest, HeadlessRequest, OnboardRequest};

/// High-level commands emitted by pure view functions and handled by App / Tokio worker.
#[derive(Debug, Clone)]
pub enum UiAction {
    RefreshAll,
    RefreshProject { path: PathBuf, with_remote: bool },
    RefreshR2 { force: bool },
    RefreshHealth,
    PickDirectory { scan: bool },
    AddProject(PathBuf),
    ScanDirectory(PathBuf),
    RemoveProject(PathBuf),
    TogglePinProject(PathBuf),
    PreviewOnboard(OnboardRequest),
    ApplyOnboard(OnboardRequest),
    Dispatch(DispatchRequest),
    DispatchHeadless(HeadlessRequest),
    LoadRunDetail {
        slug: String,
        run_id: u64,
        include_logs: bool,
    },
    PullArtifacts {
        dir: PathBuf,
        run_id: Option<u64>,
        artifact: Option<String>,
        force: bool,
    },
    RefreshArtifacts,
    LoadBundleDetail(String),
    PruneArtifacts,
    LoadTextPreview {
        path: PathBuf,
        max_bytes: usize,
    },
    RequestImage(PathBuf),
    RequestThumb(PathBuf),
    SetHubRoot(PathBuf),
    ToggleTheme(ThemeMode),
    CopyText {
        label: String,
        text: String,
    },
}

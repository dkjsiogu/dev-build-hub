use crate::theme::ThemeMode;
use egui::{ColorImage, TextureHandle, TextureOptions};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use stratos_core::{
    activity::{ActiveAgentOp, AgentEvent},
    config,
    model::{
        ArtifactBundle, ArtifactTextPreview, HubHealth, OnboardResult, ProjectSnapshot, PullResult,
        R2UsageReport, RunDetail, RunSummary, StratosConfig,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavSection {
    Monitor,
    Fleet,
    Artifacts,
    Radar,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactViewTab {
    Auto,
    Images,
    Report,
    Text,
    Binaries,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectorTab {
    Actions,
    Runs,
    Artifacts,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub message: String,
    pub is_error: bool,
    pub created_at: Instant,
}

impl Toast {
    pub fn info(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            is_error: false,
            created_at: Instant::now(),
        }
    }

    pub fn error(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
            is_error: true,
            created_at: Instant::now(),
        }
    }

    pub fn is_expired(&self) -> bool {
        self.created_at.elapsed() > Duration::from_secs(if self.is_error { 7 } else { 4 })
    }
}

/// Form state for dispatching builds or MC headless studio shots.
#[derive(Debug, Clone)]
pub struct DispatchForm {
    pub branch: String,
    pub push_first: bool,
    pub with_headless: bool,
    pub headless_prefix: String,
    pub no_secrets: bool,
    pub scenarios: String,
    pub props_multiline: String,
    pub artifact_name: String,
}

impl Default for DispatchForm {
    fn default() -> Self {
        Self {
            branch: String::new(),
            push_first: false,
            with_headless: true,
            headless_prefix: String::new(),
            no_secrets: false,
            scenarios: "coreStudioShot".to_owned(),
            props_multiline: String::new(),
            artifact_name: String::new(),
        }
    }
}

impl DispatchForm {
    pub fn sync_from_project(&mut self, proj: &ProjectSnapshot) {
        self.branch = proj.git.branch.clone().unwrap_or_else(|| "main".to_owned());
        self.headless_prefix = proj.toolchain.mod_id.clone().unwrap_or_default();
        self.artifact_name = format!("{}-headless", proj.name);
        self.push_first = proj.git.ahead > 0;
    }
}

/// Active live run dispatched from GUI.
#[derive(Debug, Clone)]
pub struct LiveOpEntry {
    pub project_path: PathBuf,
    pub workflow: String,
    pub run_id: Option<u64>,
    pub run_url: Option<String>,
    pub summary: Option<RunSummary>,
    pub detail: Option<RunDetail>,
    pub started_at: Instant,
    pub active: bool,
    pub note: String,
}

/// Bounded LRU GPU texture cache so browsing dozens of 1080p/4K MC StudioShots
/// stays ultra-crisp and never bloats RAM/VRAM.
pub struct ImageCache {
    max_entries: usize,
    order: VecDeque<PathBuf>,
    textures: HashMap<PathBuf, TextureHandle>,
    pending: HashMap<PathBuf, Instant>,
    failed: HashMap<PathBuf, String>,
}

impl ImageCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            order: VecDeque::new(),
            textures: HashMap::new(),
            pending: HashMap::new(),
            failed: HashMap::new(),
        }
    }

    pub fn get(&mut self, path: &Path) -> Option<&TextureHandle> {
        if self.textures.contains_key(path) {
            if let Some(pos) = self.order.iter().position(|p| p == path) {
                if let Some(item) = self.order.remove(pos) {
                    self.order.push_back(item);
                }
            }
            return self.textures.get(path);
        }
        None
    }

    pub fn is_pending(&self, path: &Path) -> bool {
        self.pending.contains_key(path)
    }

    pub fn mark_pending(&mut self, path: PathBuf) {
        self.pending.insert(path, Instant::now());
    }

    pub fn error_for(&self, path: &Path) -> Option<&str> {
        self.failed.get(path).map(String::as_str)
    }

    pub fn insert_decoded(&mut self, ctx: &egui::Context, path: PathBuf, image: ColorImage) {
        self.pending.remove(&path);
        self.failed.remove(&path);

        if !self.textures.contains_key(&path) {
            while self.textures.len() >= self.max_entries {
                if let Some(evict) = self.order.pop_front() {
                    self.textures.remove(&evict);
                } else {
                    break;
                }
            }
            self.order.push_back(path.clone());
        }

        let name = format!("shot:{}", path.display());
        let handle = ctx.load_texture(name, image, TextureOptions::LINEAR);
        self.textures.insert(path, handle);
    }

    pub fn insert_failed(&mut self, path: PathBuf, err: String) {
        self.pending.remove(&path);
        self.failed.insert(path, err);
    }
}

/// Fullscreen zoomable / pannable / A-B comparable MC StudioShot Lightbox.
#[derive(Debug, Clone)]
pub struct LightboxState {
    pub images: Vec<PathBuf>,
    pub index: usize,
    pub compare_index: Option<usize>,
    pub zoom: f32,
    pub pan: egui::Vec2,
    pub fit_mode: bool,
}

impl LightboxState {
    pub fn open(images: Vec<PathBuf>, index: usize) -> Self {
        let clamped = index.min(images.len().saturating_sub(1));
        Self {
            images,
            index: clamped,
            compare_index: None,
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
            fit_mode: true,
        }
    }

    pub fn current(&self) -> Option<&PathBuf> {
        self.images.get(self.index)
    }

    pub fn compare_target(&self) -> Option<&PathBuf> {
        self.compare_index.and_then(|idx| self.images.get(idx))
    }

    pub fn step(&mut self, delta: isize) {
        if self.images.is_empty() {
            return;
        }
        let len = self.images.len() as isize;
        self.index = (self.index as isize + delta).rem_euclid(len) as usize;
        self.reset_view();
    }

    pub fn reset_view(&mut self) {
        self.zoom = 1.0;
        self.pan = egui::Vec2::ZERO;
        self.fit_mode = true;
    }
}

pub struct AppState {
    pub theme: ThemeMode,
    pub nav: NavSection,
    pub config: StratosConfig,
    pub health: Option<HubHealth>,
    pub r2_report: Option<R2UsageReport>,
    pub r2_loading: bool,

    pub projects: Vec<ProjectSnapshot>,
    pub fleet_loading: bool,
    pub refreshing_paths: HashMap<PathBuf, Instant>,

    pub search: String,

    // Selected project & Inspector workbench
    pub selected_project: Option<PathBuf>,
    pub inspector_tab: InspectorTab,
    pub form: DispatchForm,

    // Onboard preview result per selected project
    pub onboard_preview: Option<(PathBuf, OnboardResult)>,
    pub onboard_busy: bool,

    // Run detail & virtualized log viewer
    pub selected_run_id: Option<u64>,
    pub run_detail: Option<RunDetail>,
    pub run_detail_loading: bool,
    pub latest_run_details: HashMap<PathBuf, RunDetail>,
    pub log_filter: String,
    pub log_errors_only: bool,

    // Artifacts vault (live-synced across Agent CLI & GUI) + MC StudioShot preview
    pub artifact_bundles: Vec<ArtifactBundle>,
    pub selected_bundle_id: Option<String>,
    pub artifact_project_filter: Option<PathBuf>,
    pub artifact_view_tab: ArtifactViewTab,
    pub artifact_search: String,
    pub selected_preview_file: Option<PathBuf>,
    pub text_preview: Option<ArtifactTextPreview>,
    pub text_preview_loading: bool,
    pub text_preview_error: Option<String>,
    pub text_preview_filter: String,
    pub pulled_by_project: HashMap<PathBuf, PullResult>,
    pub pull_busy: bool,
    pub images: ImageCache,
    pub thumbs: ImageCache,
    pub lightbox: Option<LightboxState>,

    // Live ops queue (GUI-dispatched) + External Agent CLI live telemetry!
    pub live_ops: Vec<LiveOpEntry>,
    pub agent_active_ops: Vec<ActiveAgentOp>,
    pub agent_events: Vec<AgentEvent>,
    pub last_sync_at: Option<chrono::DateTime<chrono::Utc>>,
    pub dispatch_busy: bool,

    // Manual path entry popup fallback (also works alongside native kdialog picker)
    pub manual_add_open: bool,
    pub manual_path_input: String,
    pub manual_is_scan: bool,
    pub hub_root_input: String,

    // Radar filter
    pub radar_filter: String,

    // Ephemeral toasts
    pub toasts: Vec<Toast>,
}

impl AppState {
    pub fn new(config: StratosConfig) -> Self {
        let theme = ThemeMode::from_config_str(config.theme.as_deref());
        let hub_root_input = config
            .hub_root
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        Self {
            theme,
            nav: NavSection::Monitor,
            config,
            health: None,
            r2_report: None,
            r2_loading: false,
            projects: Vec::new(),
            fleet_loading: false,
            refreshing_paths: HashMap::new(),
            search: String::new(),
            selected_project: None,
            inspector_tab: InspectorTab::Actions,
            form: DispatchForm::default(),
            onboard_preview: None,
            onboard_busy: false,
            selected_run_id: None,
            run_detail: None,
            run_detail_loading: false,
            latest_run_details: HashMap::new(),
            log_filter: String::new(),
            log_errors_only: false,
            artifact_bundles: Vec::new(),
            selected_bundle_id: None,
            artifact_project_filter: None,
            artifact_view_tab: ArtifactViewTab::Auto,
            artifact_search: String::new(),
            selected_preview_file: None,
            text_preview: None,
            text_preview_loading: false,
            text_preview_error: None,
            text_preview_filter: String::new(),
            pulled_by_project: HashMap::new(),
            pull_busy: false,
            images: ImageCache::new(12),
            thumbs: ImageCache::new(64),
            lightbox: None,
            live_ops: Vec::new(),
            agent_active_ops: Vec::new(),
            agent_events: Vec::new(),
            last_sync_at: None,
            dispatch_busy: false,
            manual_add_open: false,
            manual_path_input: String::new(),
            manual_is_scan: false,
            hub_root_input,
            radar_filter: String::new(),
            toasts: Vec::new(),
        }
    }

    pub fn push_toast(&mut self, toast: Toast) {
        self.toasts.push(toast);
        if self.toasts.len() > 4 {
            self.toasts.remove(0);
        }
    }

    pub fn selected_snapshot(&self) -> Option<&ProjectSnapshot> {
        let sel = self.selected_project.as_ref()?;
        self.projects.iter().find(|p| &p.path == sel)
    }

    pub fn upsert_project(&mut self, snap: ProjectSnapshot) {
        self.refreshing_paths.remove(&snap.path);
        if let Some(existing) = self.projects.iter_mut().find(|p| p.path == snap.path) {
            *existing = snap;
        } else {
            self.projects.push(snap);
            self.projects.sort_by_key(|a| a.name.to_lowercase());
        }
    }

    pub fn select_project(&mut self, path: PathBuf) {
        let changed = self.selected_project.as_ref() != Some(&path);
        self.selected_project = Some(path.clone());
        if changed {
            self.selected_run_id = None;
            self.run_detail = None;
            if let Some(snap) = self.projects.iter().find(|p| p.path == path).cloned() {
                self.form.sync_from_project(&snap);
            }
        }
    }

    pub fn bundles_for_project(&self, project_path: &Path) -> Vec<&ArtifactBundle> {
        self.artifact_bundles
            .iter()
            .filter(|b| config::same_path(&b.project_path, project_path))
            .collect()
    }

    pub fn latest_bundle_for_project(&self, project_path: &Path) -> Option<&ArtifactBundle> {
        self.artifact_bundles
            .iter()
            .find(|b| config::same_path(&b.project_path, project_path))
    }

    pub fn select_artifact_bundle(&mut self, id: String) {
        let changed = self.selected_bundle_id.as_deref() != Some(id.as_str());
        self.selected_bundle_id = Some(id);
        if changed {
            self.artifact_view_tab = ArtifactViewTab::Auto;
            self.artifact_search.clear();
            self.selected_preview_file = None;
            self.text_preview = None;
            self.text_preview_loading = false;
            self.text_preview_error = None;
            self.text_preview_filter.clear();
        }
    }

    pub fn jump_to_project_artifacts(&mut self, project_path: PathBuf) {
        self.artifact_project_filter = Some(project_path.clone());
        if let Some(bundle_id) = self
            .latest_bundle_for_project(&project_path)
            .map(|b| b.id.clone())
        {
            self.select_artifact_bundle(bundle_id);
        }
        self.nav = NavSection::Artifacts;
    }
}

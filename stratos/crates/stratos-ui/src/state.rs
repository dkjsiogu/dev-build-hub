use crate::theme::ThemeMode;
use egui::{ColorImage, TextureHandle, TextureOptions};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use stratos_core::{
    activity::{ActiveAgentOp, AgentEvent},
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

/// Bounded LRU GPU texture cache with both entry and RGBA byte budgets so browsing
/// dozens of 1080p/4K MC StudioShots stays crisp and never bloats RAM/VRAM.
pub struct ImageCache {
    max_entries: usize,
    max_bytes: usize,
    bytes_used: usize,
    order: VecDeque<PathBuf>,
    sizes: HashMap<PathBuf, usize>,
    textures: HashMap<PathBuf, TextureHandle>,
    pending: HashMap<PathBuf, Instant>,
    failed: HashMap<PathBuf, String>,
}

impl ImageCache {
    pub fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries,
            max_bytes,
            bytes_used: 0,
            order: VecDeque::new(),
            sizes: HashMap::new(),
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
        let incoming = image.width().saturating_mul(image.height()).saturating_mul(4);
        self.pending.remove(&path);
        self.failed.remove(&path);

        if let Some(old_bytes) = self.sizes.remove(&path) {
            self.bytes_used = self.bytes_used.saturating_sub(old_bytes);
            self.textures.remove(&path);
            if let Some(pos) = self.order.iter().position(|p| p == &path) {
                self.order.remove(pos);
            }
        }

        while !self.order.is_empty()
            && (self.bytes_used.saturating_add(incoming) > self.max_bytes
                || self.textures.len() >= self.max_entries)
        {
            if let Some(evict) = self.order.pop_front() {
                self.textures.remove(&evict);
                if let Some(evict_bytes) = self.sizes.remove(&evict) {
                    self.bytes_used = self.bytes_used.saturating_sub(evict_bytes);
                }
            } else {
                break;
            }
        }

        let name = format!("shot:{}", path.display());
        let handle = ctx.load_texture(name, image, TextureOptions::LINEAR);
        self.order.push_back(path.clone());
        self.sizes.insert(path.clone(), incoming);
        self.bytes_used = self.bytes_used.saturating_add(incoming);
        self.textures.insert(path, handle);
    }

    pub fn insert_failed(&mut self, path: PathBuf, err: String) {
        self.pending.remove(&path);
        self.failed.insert(path, err);
    }

    pub fn clear(&mut self) {
        self.order.clear();
        self.sizes.clear();
        self.textures.clear();
        self.pending.clear();
        self.failed.clear();
        self.bytes_used = 0;
    }

    #[cfg(test)]
    pub fn bytes_used(&self) -> usize {
        self.bytes_used
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.textures.len()
    }
}

/// Memoized line-filter result for GitHub run logs (avoids scanning 20k lines every frame).
#[derive(Debug, Default)]
pub struct FilteredLineCache {
    key: (u64, usize, String, bool),
    pub indices: Vec<usize>,
}

impl FilteredLineCache {
    pub fn clear(&mut self) {
        self.key = (0, 0, String::new(), false);
        self.indices.clear();
    }

    pub fn get_or_compute(
        &mut self,
        run_id: u64,
        lines: &[String],
        query: &str,
        errors_only: bool,
    ) -> &[usize] {
        let trimmed = query.trim();
        let hit = !self.indices.is_empty()
            || (self.key.0 == run_id && self.key.1 == lines.len());
        let key_matches = hit
            && self.key.0 == run_id
            && self.key.1 == lines.len()
            && self.key.2 == trimmed
            && self.key.3 == errors_only;
        if !key_matches {
            let q = trimmed.to_lowercase();
            self.indices = lines
                .iter()
                .enumerate()
                .filter(|(_, line)| {
                    if !errors_only && q.is_empty() {
                        return true;
                    }
                    let low = line.to_lowercase();
                    if errors_only {
                        let keep = low.contains("error")
                            || low.contains("fail")
                            || low.contains("warn")
                            || low.contains("from-cache")
                            || low.contains("sccache")
                            || low.contains("汇总")
                            || low.contains("pass");
                        if !keep {
                            return false;
                        }
                    }
                    q.is_empty() || low.contains(&q)
                })
                .map(|(i, _)| i)
                .collect();
            self.key = (run_id, lines.len(), trimmed.to_owned(), errors_only);
        }
        &self.indices
    }
}

/// Memoized line-span index and filter result for artifact text previews.
#[derive(Debug, Default)]
pub struct TextFilterCache {
    key: (PathBuf, u64, String),
    content_key: (PathBuf, u64),
    line_ranges: Vec<(usize, usize)>,
    pub indices: Vec<usize>,
}

impl TextFilterCache {
    pub fn clear(&mut self) {
        self.key = (PathBuf::new(), 0, String::new());
        self.content_key = (PathBuf::new(), 0);
        self.line_ranges.clear();
        self.indices.clear();
    }

    pub fn update<'a>(
        &'a mut self,
        path: &Path,
        total_bytes: u64,
        content: &str,
        query: &str,
    ) -> (&'a [usize], &'a [(usize, usize)]) {
        if self.content_key.0 != path
            || self.content_key.1 != total_bytes
            || (self.line_ranges.is_empty() && !content.is_empty())
        {
            self.line_ranges.clear();
            if !content.is_empty() {
                let mut start = 0usize;
                for chunk in content.split('\n') {
                    let raw_len = chunk.len();
                    let line = chunk.strip_suffix('\r').unwrap_or(chunk);
                    self.line_ranges.push((start, start + line.len()));
                    start += raw_len + 1;
                }
                if content.ends_with('\n') {
                    self.line_ranges.pop();
                }
            }
            self.content_key = (path.to_path_buf(), total_bytes);
            self.key = (PathBuf::new(), 0, String::new());
        }

        let trimmed = query.trim();
        let key_matches = self.key.0 == path
            && self.key.1 == total_bytes
            && self.key.2 == trimmed
            && !(self.indices.is_empty() && !self.line_ranges.is_empty() && trimmed.is_empty());
        if !key_matches {
            if trimmed.is_empty() {
                self.indices = (0..self.line_ranges.len()).collect();
            } else {
                let q = trimmed.to_lowercase();
                self.indices = self
                    .line_ranges
                    .iter()
                    .enumerate()
                    .filter(|(_, &(s, e))| content[s..e].to_lowercase().contains(&q))
                    .map(|(i, _)| i)
                    .collect();
            }
            self.key = (path.to_path_buf(), total_bytes, trimmed.to_owned());
        }

        (&self.indices, &self.line_ranges)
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
    pub r2_error: Option<String>,
    pub r2_loading: bool,

    pub projects: Vec<ProjectSnapshot>,
    pub fleet_loading: bool,
    pub fleet_generation: u64,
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
    pub log_filter_cache: FilteredLineCache,

    // Artifacts vault (compact summaries + on-demand detail) + MC StudioShot preview
    pub artifact_bundles: Vec<ArtifactBundle>,
    pub latest_bundle_by_project: HashMap<PathBuf, usize>,
    pub selected_bundle_id: Option<String>,
    pub selected_bundle_detail: Option<ArtifactBundle>,
    pub bundle_detail_seq: u64,
    pub bundle_detail_loading: bool,
    pub bundle_detail_error: Option<(String, String)>,
    pub artifacts_index_seq: u64,
    pub bundle_list_search: String,
    pub artifact_project_filter: Option<PathBuf>,
    pub artifact_view_tab: ArtifactViewTab,
    pub artifact_search: String,
    pub artifact_images_reverse: bool,
    pub selected_preview_file: Option<PathBuf>,
    pub text_preview: Option<ArtifactTextPreview>,
    pub text_preview_loading: bool,
    pub text_preview_error: Option<String>,
    pub text_preview_filter: String,
    pub text_filter_cache: TextFilterCache,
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
            r2_error: None,
            r2_loading: false,
            projects: Vec::new(),
            fleet_loading: false,
            fleet_generation: 0,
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
            log_filter_cache: FilteredLineCache::default(),
            artifact_bundles: Vec::new(),
            latest_bundle_by_project: HashMap::new(),
            selected_bundle_id: None,
            selected_bundle_detail: None,
            bundle_detail_seq: 0,
            bundle_detail_loading: false,
            bundle_detail_error: None,
            artifacts_index_seq: 0,
            bundle_list_search: String::new(),
            artifact_project_filter: None,
            artifact_view_tab: ArtifactViewTab::Auto,
            artifact_search: String::new(),
            artifact_images_reverse: false,
            selected_preview_file: None,
            text_preview: None,
            text_preview_loading: false,
            text_preview_error: None,
            text_preview_filter: String::new(),
            text_filter_cache: TextFilterCache::default(),
            pulled_by_project: HashMap::new(),
            pull_busy: false,
            images: ImageCache::new(8, 64 * 1024 * 1024),
            thumbs: ImageCache::new(96, 32 * 1024 * 1024),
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
            self.log_filter_cache.clear();
            if let Some(snap) = self.projects.iter().find(|p| p.path == path).cloned() {
                self.form.sync_from_project(&snap);
            }
        }
    }

    pub fn is_project_pinned(&self, project_path: &Path) -> bool {
        self.config
            .projects
            .iter()
            .any(|e| e.pinned && e.path == project_path)
    }

    pub fn is_viewing_artifacts(&self) -> bool {
        self.nav == NavSection::Artifacts
            || (self.nav == NavSection::Fleet && self.inspector_tab == InspectorTab::Artifacts)
    }

    pub fn set_artifact_bundles(&mut self, bundles: Vec<ArtifactBundle>) {
        let mut latest: HashMap<PathBuf, usize> = HashMap::new();
        for (idx, bundle) in bundles.iter().enumerate() {
            match latest.get(&bundle.project_path) {
                Some(&prev_idx) if bundles[prev_idx].pulled_at >= bundle.pulled_at => {}
                _ => {
                    latest.insert(bundle.project_path.clone(), idx);
                }
            }
        }
        self.latest_bundle_by_project = latest;
        self.artifact_bundles = bundles;
    }

    pub fn bundle_indices_for_project(&self, project_path: &Path) -> Vec<usize> {
        self.artifact_bundles
            .iter()
            .enumerate()
            .filter_map(|(idx, b)| (b.project_path == project_path).then_some(idx))
            .collect()
    }

    pub fn latest_bundle_for_project(&self, project_path: &Path) -> Option<&ArtifactBundle> {
        let &idx = self.latest_bundle_by_project.get(project_path)?;
        self.artifact_bundles.get(idx)
    }

    pub fn select_artifact_bundle(&mut self, id: String) -> bool {
        let changed = self.selected_bundle_id.as_deref() != Some(id.as_str());
        self.selected_bundle_id = Some(id);
        if changed {
            self.selected_bundle_detail = None;
            self.bundle_detail_loading = false;
            self.bundle_detail_error = None;
            self.artifact_view_tab = ArtifactViewTab::Auto;
            self.artifact_search.clear();
            self.selected_preview_file = None;
            self.text_preview = None;
            self.text_preview_loading = false;
            self.text_preview_error = None;
            self.text_preview_filter.clear();
            self.text_filter_cache.clear();
        }
        changed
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

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration as ChronoDuration, Utc};

    #[test]
    fn image_cache_evicts_by_byte_budget_and_clears() {
        let ctx = egui::Context::default();
        // Each 10x10 RGBA image = 400 bytes; budget 900 bytes holds at most 2.
        let mut cache = ImageCache::new(10, 900);
        let mk = || ColorImage::new([10, 10], egui::Color32::WHITE);

        cache.insert_decoded(&ctx, PathBuf::from("a.png"), mk());
        cache.insert_decoded(&ctx, PathBuf::from("b.png"), mk());
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.bytes_used(), 800);

        // Touch a.png so b.png becomes LRU.
        assert!(cache.get(Path::new("a.png")).is_some());
        cache.insert_decoded(&ctx, PathBuf::from("c.png"), mk());
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.bytes_used(), 800);
        assert!(cache.get(Path::new("a.png")).is_some());
        assert!(cache.get(Path::new("b.png")).is_none());
        assert!(cache.get(Path::new("c.png")).is_some());

        cache.clear();
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.bytes_used(), 0);
    }

    #[test]
    fn latest_bundle_map_and_select_reset_detail() {
        let mut state = AppState::new(StratosConfig::default());
        let proj = PathBuf::from("/tmp/demo-proj");
        let now = Utc::now();
        state.set_artifact_bundles(vec![
            ArtifactBundle {
                id: "old".to_owned(),
                project_path: proj.clone(),
                pulled_at: now - ChronoDuration::seconds(60),
                ..ArtifactBundle::default()
            },
            ArtifactBundle {
                id: "new".to_owned(),
                project_path: proj.clone(),
                pulled_at: now,
                ..ArtifactBundle::default()
            },
        ]);
        assert_eq!(state.latest_bundle_for_project(&proj).map(|b| b.id.as_str()), Some("new"));
        assert_eq!(state.bundle_indices_for_project(&proj), vec![0, 1]);

        assert!(state.select_artifact_bundle("new".to_owned()));
        assert!(!state.select_artifact_bundle("new".to_owned()));
        state.selected_bundle_detail = Some(ArtifactBundle {
            id: "new".to_owned(),
            ..ArtifactBundle::default()
        });
        assert!(state.select_artifact_bundle("old".to_owned()));
        assert!(state.selected_bundle_detail.is_none());
    }

    #[test]
    fn filtered_line_and_text_caches_match_expected_indices() {
        let mut log_cache = FilteredLineCache::default();
        let lines = vec![
            "ok line".to_owned(),
            "WARN: minor issue".to_owned(),
            "ERROR: build failed".to_owned(),
        ];
        assert_eq!(log_cache.get_or_compute(1, &lines, "", true), &[1, 2]);
        assert_eq!(log_cache.get_or_compute(1, &lines, "failed", true), &[2]);
        assert_eq!(log_cache.get_or_compute(1, &lines, "", false), &[0, 1, 2]);

        let mut text_cache = TextFilterCache::default();
        let content = "alpha\r\nbeta gamma\nDELTA\n";
        let (idx, ranges) = text_cache.update(Path::new("a.json"), content.len() as u64, content, "gamma");
        assert_eq!(idx, &[1]);
        assert_eq!(ranges.len(), 3);
        assert_eq!(&content[ranges[0].0..ranges[0].1], "alpha");
        assert_eq!(&content[ranges[1].0..ranges[1].1], "beta gamma");
        assert_eq!(&content[ranges[2].0..ranges[2].1], "DELTA");
    }
}

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use egui::{ColorImage, Context, TextureHandle, TextureOptions};

use crate::import::{self, ImportEvent, ImportSummary};
use crate::index::store::Store;
use crate::index::{self, IndexEvent, IndexSource};
use crate::library::{self, Library, LibraryKind};
use crate::location::{GeoPoint, LocationStore};
use crate::map::MapState;
use crate::model::Photo;
use crate::rating::Rating;
use crate::thumbs::{ThumbResult, ThumbService, ViewerLoader, ViewerResult};
use crate::ui;
use crate::ui::theme::ThemeMode;
use crate::util;

pub const MAX_THUMB_TEXTURES: usize = 600;
/// Approximate memory budget for cached grid thumbnails and viewer images.
const MAX_THUMB_TEXTURE_BYTES: usize = 64 * 1024 * 1024;
const MAX_VIEWER_TEXTURES: usize = 3;
const MAX_VIEWER_TEXTURE_BYTES: usize = 80 * 1024 * 1024;

/// Pages shown on the left rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Gallery,
    Local,
    Cloud,
    Albums,
    Favorites,
    Videos,
    Map,
}

impl Tab {
    pub fn title(self) -> &'static str {
        match self {
            Tab::Gallery => "Gallery",
            Tab::Local => "Local only",
            Tab::Cloud => "Cloud only",
            Tab::Albums => "Albums",
            Tab::Favorites => "Favorites",
            Tab::Videos => "Videos",
            Tab::Map => "Map",
        }
    }
}

/// Default thumbnail size for the Zoom slider, in pixels.
pub const DEFAULT_TILE_SIZE: f32 = 192.0;

/// How grid tiles are shaped: equal squares, aspect-ratio rows (river), or
/// rows stretched to fill the width (fill).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Square,
    River,
    Fill,
}

/// Graphics backend used by eframe. Vulkan is the default; OpenGL is the fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphicsBackend {
    Vulkan,
    OpenGl,
}

impl GraphicsBackend {
    pub fn label(self) -> &'static str {
        match self {
            GraphicsBackend::Vulkan => "Vulkan",
            GraphicsBackend::OpenGl => "OpenGL",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            GraphicsBackend::Vulkan => "vulkan",
            GraphicsBackend::OpenGl => "opengl",
        }
    }

    pub fn from_key(key: Option<&str>) -> Self {
        match key {
            Some("opengl") => GraphicsBackend::OpenGl,
            _ => GraphicsBackend::Vulkan,
        }
    }
}

/// Read the saved renderer choice before eframe starts.
pub fn saved_graphics_backend() -> GraphicsBackend {
    let store = Store::new(util::app_data_dir().join("index.db"));
    GraphicsBackend::from_key(store.get_meta("renderer").as_deref())
}

static RESTART_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Ask the main loop to start Bunnery again after this window closes.
pub fn request_restart() {
    RESTART_REQUESTED.store(true, Ordering::SeqCst);
}

/// Take and clear the pending restart request.
pub fn take_restart_requested() -> bool {
    RESTART_REQUESTED.swap(false, Ordering::SeqCst)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KindFilter {
    All,
    Photos,
    Videos,
}

impl KindFilter {
    pub fn label(self) -> &'static str {
        match self {
            KindFilter::All => "All kinds",
            KindFilter::Photos => "Photos",
            KindFilter::Videos => "Videos",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateFilter {
    Any,
    Today,
    Last7Days,
    Last30Days,
    ThisYear,
    LastYear,
    Year(i32),
}

impl DateFilter {
    pub fn label(self) -> String {
        match self {
            DateFilter::Any => "Any time".to_string(),
            DateFilter::Today => "Today".to_string(),
            DateFilter::Last7Days => "Last 7 days".to_string(),
            DateFilter::Last30Days => "Last 30 days".to_string(),
            DateFilter::ThisYear => "This year".to_string(),
            DateFilter::LastYear => "Last year".to_string(),
            DateFilter::Year(year) => format!("Year {year}"),
        }
    }

    pub fn matches(self, ms: i64, now_ms: i64) -> bool {
        if self == DateFilter::Any {
            return true;
        }
        if ms <= 0 {
            return false;
        }
        match self {
            DateFilter::Any => true,
            DateFilter::Today => util::day_bucket(ms) == util::day_bucket(now_ms),
            DateFilter::Last7Days => ms >= now_ms - 7 * 86_400_000,
            DateFilter::Last30Days => ms >= now_ms - 30 * 86_400_000,
            DateFilter::ThisYear => util::local_year(ms) == util::local_year(now_ms),
            DateFilter::LastYear => util::local_year(ms) == util::local_year(now_ms) - 1,
            DateFilter::Year(year) => util::local_year(ms) == year,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceFilter {
    All,
    Local,
    Cloud,
}

impl SourceFilter {
    pub fn label(self) -> &'static str {
        match self {
            SourceFilter::All => "Anywhere",
            SourceFilter::Local => "Local only",
            SourceFilter::Cloud => "Cloud only",
        }
    }
}

/// An entry in a mixed photo and video view, such as Favorites or an open album.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FavoriteItem {
    Photo(usize),
    Video(usize),
}

/// Cover image for an album: its newest photo, or a video when the album has no photos.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlbumCover {
    Photo(usize),
    Video(usize),
}

#[derive(Clone, Copy)]
pub struct SelectionDrag {
    pub start: egui::Pos2,
    pub current: egui::Pos2,
    pub active: bool,
    pub additive: bool,
}

pub struct DeleteConfirmState {
    pub photos: Vec<Photo>,
    pub delete_from_disk: bool,
}

pub struct TextureEntry {
    pub texture: TextureHandle,
    pub last_used: u64,
    /// Thumbnail size range of this texture.
    pub bucket: u32,
    /// Approximate texture memory, in bytes.
    pub bytes: usize,
}

/// A folder in the Pictures folders, shown as an album.
pub struct AlbumInfo {
    pub key: String,
    pub name: String,
    pub count: usize,
    /// Newest photo (or video) used as the cover.
    pub cover: AlbumCover,
}

struct ScreenshotCapture {
    started: Instant,
    known_files: HashSet<String>,
    clipboard_seq: u32,
    candidate: Option<(PathBuf, u64)>,
    clipboard_changed_at: Option<Instant>,
    overlay_seen: bool,
    overlay_gone_at: Option<Instant>,
}

pub struct ViewerState {
    /// Position in the viewer's photo list.
    pub pos: usize,
    /// Photo indexes the viewer can step through.
    pub playlist: Vec<usize>,
    pub current_id: u64,
    /// 1.0 means "fit to window".
    pub zoom: f32,
    pub pan: egui::Vec2,
    pub loading: bool,
    /// Cloud service the photo is being downloaded from, if any.
    pub downloading: Option<crate::cloud::CloudProvider>,
    pub error: Option<String>,
    /// EXIF fields read for the current photo, when the file is available.
    pub exif: Option<crate::exif_info::ExifInfo>,
    /// Develop adjustments for the current photo, when it is a RAW file.
    pub raw: Option<crate::raw_develop::RawAdjustments>,
    /// Last RAW export result shown in the develop panel.
    pub raw_status: Option<String>,
    /// True while the RAW develop panel shows the original preview.
    pub raw_show_original: bool,
    /// True while the left RAW develop panel is open.
    pub left_panel_open: bool,
    /// True while the right info panel is open.
    pub right_panel_open: bool,
    /// Drawing edits for the current photo while the Edit panel is open.
    pub edit: Option<crate::image_edit::EditState>,
    /// Last image edit result shown in the edit panel.
    pub edit_status: Option<String>,
    /// True while the base image for the Edit panel is loading.
    pub edit_loading: bool,
    /// True when the Edit panel could not load its base image.
    pub edit_failed: bool,
    /// Saved strokes kept while the Edit panel is closed.
    pub edit_strokes: Vec<crate::image_edit::EditStroke>,
    /// Brush tool and color kept while the Edit panel is closed.
    pub edit_tool: crate::image_edit::EditTool,
    pub edit_color: [u8; 3],
    /// Swipe gesture state.
    pub swipe_active: bool,
    pub swipe_dx: f32,
    pub wheel_acc: f32,
    pub wheel_scroll_last: f64,
    pub wheel_lock: bool,
    /// Slide animation after moving to the previous or next photo.
    pub slide_dir: f32,
    pub slide_started: f64,
}

/// Feedback shown over the video after a play or pause click.
#[derive(Clone, Copy)]
pub struct VideoClickFeedback {
    pub started: f64,
    pub show_pause: bool,
}

/// A video open in Bunnery's own player.
pub struct VideoViewerState {
    pub playlist: Vec<Photo>,
    pub pos: usize,
    pub player: crate::video::VideoPlayer,
    pub texture: Option<TextureHandle>,
    pub status: crate::video::VideoStatus,
    pub fullscreen: bool,
    pub shuffle: bool,
    pub repeat: bool,
    pub was_ended: bool,
    /// Time of the last mouse or keyboard input, for hiding the controls.
    pub last_activity: f64,
    pub menu_open: bool,
    pub show_info: bool,
    pub seek_dragging: bool,
    pub volume_dragging: bool,
    pub click_feedback: Option<VideoClickFeedback>,
}

/// Health shown by the sidebar status indicator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppHealth {
    Ok,
    Warning,
    Error,
    Scanning,
}

pub struct AppStatus {
    pub health: AppHealth,
    pub tooltip: String,
}

pub struct BunneryApp {
    pub tab: Tab,
    /// Folder key and display name of the open album, when in the Albums tab.
    pub open_album: Option<(String, String)>,
    pub photos: Vec<Photo>,
    pub filtered: Vec<usize>,
    pub videos: Vec<Photo>,
    pub filtered_videos: Vec<usize>,
    /// Exact cloud/local duplicate groups; local files are preferred.
    pub duplicates: crate::duplicates::DuplicateIndex,
    /// Show grouped duplicates as one item.
    pub group_duplicates: bool,
    /// Favorites tab: favorite photos and videos together, newest first.
    pub favorite_items: Vec<FavoriteItem>,
    /// Open album: its photos and videos together, newest first.
    pub album_items: Vec<FavoriteItem>,
    /// Gallery: photos and videos together, newest first.
    pub gallery_items: Vec<FavoriteItem>,
    /// Selected photo and video ids for multi-select actions.
    pub selected_ids: HashSet<u64>,
    /// Last clicked item for Shift+click range selection.
    pub selection_anchor: Option<u64>,
    /// Rectangle drag selection in the gallery grid.
    pub selection_drag: Option<SelectionDrag>,
    /// Open delete confirmation dialog.
    pub delete_confirm: Option<DeleteConfirmState>,

    // View options and filters.
    pub view_mode: ViewMode,
    pub tile_size: f32,
    pub kind_filter: KindFilter,
    pub date_filter: DateFilter,
    pub favorites_only: bool,
    pub with_location_only: bool,
    pub source_filter: SourceFilter,
    pub filter_open: bool,
    pub view_open: bool,
    pub create_open: bool,
    /// Expanded floating sidebar state and animation progress.
    pub sidebar_expanded: bool,
    pub sidebar_progress: f32,
    pub sidebar_last_frame: f64,
    /// Last nav icon clicked once, with its time, for the double-click toggle.
    pub sidebar_last_click: Option<(usize, f64)>,
    pub years: Vec<i32>,
    /// Items with GPS coordinates, keyed by normalized path.
    pub locations: HashMap<String, GeoPoint>,
    location_store: LocationStore,
    pub map: MapState,
    /// Ratings for all photos: EXIF ratings for local JPEG/TIFF files (cached),
    /// and the local database for cloud photos and other formats.
    pub ratings: HashMap<String, Rating>,
    /// Favorites from iCloud Photos, read from iCloud's own database.
    pub icloud_favorites: HashSet<String>,
    /// Sign-in favorites read at startup, shared with the first index refresh
    /// so it does not read the iCloud database a second time.
    icloud_favorites_shared: Arc<index::SharedFavorites>,
    /// iCloud favorites removed in Bunnery (local only, not sent to iCloud).
    cleared_favorites: HashSet<String>,
    /// Files removed from the gallery only; they stay on disk.
    hidden: HashSet<String>,
    pub albums: Vec<AlbumInfo>,
    pub query: String,
    pub focus_search: bool,
    pub scroll_generation: u64,
    pub scroll_to_top: bool,
    needs_refilter: bool,
    filter_generation: u64,
    /// Albums are rebuilt when the Albums tab is opened, not at startup.
    albums_dirty: bool,
    /// Startup background work starts after the first frame is drawn.
    startup_pending: bool,
    /// Background load of cached location points from the location database.
    locations_rx: Option<Receiver<(HashMap<String, GeoPoint>, u64)>>,

    pub source: Option<IndexSource>,
    pub indexing: bool,
    pub progress_found: usize,
    index_error: Option<String>,
    offline_libraries: Vec<String>,
    store: Store,
    /// Extra folders added in Settings, besides the Pictures folders.
    pub libraries: Vec<Library>,
    roots: Vec<PathBuf>,
    cancel: Arc<AtomicBool>,
    index_rx: Option<Receiver<IndexEvent>>,
    /// Startup read of iCloud favorites runs in the background.
    icloud_rx: Option<Receiver<HashSet<String>>>,
    /// Background copy of imported photos and videos into Pictures\Imported.
    import_rx: Option<Receiver<ImportEvent>>,
    pub importing: bool,
    /// Import progress: items done and total items.
    pub import_progress: (usize, usize),
    /// Short message shown next to the Import button after an import or error.
    pub import_notice: Option<String>,
    import_notice_until: f64,
    /// Imported files the next refresh must read from disk, even when Windows
    /// Search has not indexed them yet.
    pending_import_paths: Vec<PathBuf>,
    /// Image opened from the command line (file association). It stays in the
    /// photo list even when it is outside the indexed folders.
    external_open: Option<Photo>,
    /// Video opened from the command line. It stays in the video list too.
    external_video: Option<Photo>,
    /// True when an import finished while a refresh was running. A new refresh
    /// starts as soon as the current one ends.
    refresh_after_index: bool,
    screenshot: Option<ScreenshotCapture>,

    pub theme_mode: ThemeMode,
    pub renderer_preference: GraphicsBackend,
    pub active_renderer: GraphicsBackend,
    pub renderer_fallback: bool,
    pub settings_open: bool,
    pub settings_progress: f32,
    pub settings_last_frame: f64,
    pub settings_tab: ui::settings::SettingsTab,
    pub settings_confirm: Option<ui::settings::MaintenanceAction>,
    pub settings_notice: Option<String>,

    location_rx: Option<Receiver<crate::location::LocationScanDone>>,
    location_scan_cancel: Option<Arc<AtomicBool>>,
    pub location_scanning: bool,

    pub thumbs: ThumbService,
    pub thumb_textures: HashMap<u64, TextureEntry>,
    pub thumb_failed: HashSet<u64>,
    /// Photos stored online only; the grid shows a cloud tile instead.
    pub thumb_cloud: HashSet<u64>,
    /// Cloud photos whose automatic download failed.
    pub thumb_cloud_failed: HashSet<u64>,
    /// Cloud photo ids in view this frame.
    pub visible_cloud: HashSet<u64>,
    /// Local thumbnails in view this frame: (photo id, size range).
    pub visible_local: HashSet<(u64, u32)>,
    viewer_loader: ViewerLoader,
    pub viewer_textures: HashMap<u64, TextureHandle>,
    /// Decoded pixels of the open RAW file, before develop adjustments.
    pub raw_base: Option<(u64, ColorImage)>,
    /// Decoded pixels of the open image, before drawing edits.
    pub edit_base: Option<(u64, ColorImage)>,
    viewer_lru: Vec<u64>,
    pub viewer: Option<ViewerState>,
    pub video_viewer: Option<VideoViewerState>,

    pub frame: u64,
    window_focused: bool,
    pub layout: Option<ui::gallery::GridLayout>,
    layout_key: (u32, u64),
    pub timeline: ui::timeline::TimelineState,
}

impl BunneryApp {
    pub fn new(cc: &eframe::CreationContext<'_>, renderer_fallback: bool) -> Self {
        let ctx = &cc.egui_ctx;
        ui::theme::install(ctx);
        let active_renderer = if cc.wgpu_render_state.is_some() {
            GraphicsBackend::Vulkan
        } else {
            GraphicsBackend::OpenGl
        };
        if let Some(render_state) = &cc.wgpu_render_state {
            let info = render_state.adapter.get_info();
            crate::logging::info(format!(
                "renderer: {:?} backend, {} ({:?}) at {} ms",
                info.backend,
                info.name,
                info.device_type,
                crate::logging::startup_ms()
            ));
        } else if cc.gl.is_some() {
            crate::logging::info(format!(
                "renderer: OpenGL at {} ms",
                crate::logging::startup_ms()
            ));
        }

        let data_dir = util::app_data_dir();
        util::ensure_dir(&data_dir);
        let store = Store::new(data_dir.join("index.db"));
        let theme_mode = ThemeMode::from_key(store.get_meta("theme_mode").as_deref());
        ui::theme::apply(ctx, theme_mode);
        let renderer_preference = GraphicsBackend::from_key(store.get_meta("renderer").as_deref());
        let location_store = LocationStore::new(data_dir.join("locations.db"));
        let locations = HashMap::new();
        let libraries = store.load_libraries();
        let roots = build_roots(&libraries);
        crate::logging::info(format!(
            "pictures folders: {roots:?} ({} ms)",
            crate::logging::startup_ms()
        ));

        // Show the cached index at once; the refresh runs in the background.
        // Files that were removed since the last run are dropped by the refresh.
        let hidden = store.load_hidden();
        let mut cached = store.load_all();
        let mut cached_videos = store.load_videos();
        if !hidden.is_empty() {
            cached.retain(|photo| !hidden.contains(&photo.key()));
            cached_videos.retain(|video| !hidden.contains(&video.key()));
        }
        index::sort_photos(&mut cached);
        index::sort_photos(&mut cached_videos);
        let ratings = store.load_ratings();
        // Reading iCloud's database takes a second or more. It starts in the
        // background after the first frame, together with the index refresh.
        // The indexer uses the same result instead of reading it again.
        let icloud_favorites_shared = Arc::new(index::SharedFavorites::new());
        crate::logging::info(format!(
            "startup: loaded cached index ({} photos, {} videos, {} ratings) at {} ms",
            cached.len(),
            cached_videos.len(),
            ratings.len(),
            crate::logging::startup_ms()
        ));
        let cleared_favorites = store.load_cleared();
        let view_mode = match store.get_meta("view_mode").as_deref() {
            Some("river") => ViewMode::River,
            Some("fill") => ViewMode::Fill,
            _ => ViewMode::Square,
        };
        let group_duplicates = store
            .get_meta("group_duplicates")
            .map(|value| value != "0")
            .unwrap_or(true);
        let tile_size = store
            .get_meta("tile_size")
            .and_then(|text| text.parse::<f32>().ok())
            .map(|size| {
                // Treat the old default as the new default.
                if (size - 188.0).abs() < 0.5 {
                    DEFAULT_TILE_SIZE
                } else {
                    size
                }
            })
            .unwrap_or(DEFAULT_TILE_SIZE)
            .clamp(96.0, 320.0);

        let source = match store.get_meta("last_source").as_deref() {
            Some("windows_search") => Some(IndexSource::WindowsSearch),
            Some("local_scan") => Some(IndexSource::LocalScan),
            _ => None,
        };

        let mut app = Self {
            tab: Tab::Gallery,
            open_album: None,
            photos: cached,
            filtered: Vec::new(),
            videos: cached_videos,
            filtered_videos: Vec::new(),
            duplicates: crate::duplicates::DuplicateIndex::default(),
            group_duplicates,
            favorite_items: Vec::new(),
            album_items: Vec::new(),
            gallery_items: Vec::new(),
            selected_ids: HashSet::new(),
            selection_anchor: None,
            selection_drag: None,
            delete_confirm: None,
            view_mode,
            tile_size,
            kind_filter: KindFilter::All,
            date_filter: DateFilter::Any,
            favorites_only: false,
            with_location_only: false,
            source_filter: SourceFilter::All,
            filter_open: false,
            view_open: false,
            create_open: false,
            sidebar_expanded: false,
            sidebar_progress: 0.0,
            sidebar_last_frame: 0.0,
            sidebar_last_click: None,
            years: Vec::new(),
            locations,
            location_store,
            map: MapState::new(ctx),
            ratings,
            icloud_favorites: HashSet::new(),
            icloud_favorites_shared,
            cleared_favorites,
            hidden,
            albums: Vec::new(),
            query: String::new(),
            focus_search: false,
            scroll_generation: 0,
            scroll_to_top: false,
            needs_refilter: true,
            filter_generation: 0,
            albums_dirty: true,
            startup_pending: true,
            locations_rx: None,
            source,
            indexing: false,
            progress_found: 0,
            index_error: None,
            offline_libraries: Vec::new(),
            store,
            libraries,
            roots,
            cancel: Arc::new(AtomicBool::new(false)),
            index_rx: None,
            icloud_rx: None,
            import_rx: None,
            importing: false,
            import_progress: (0, 0),
            import_notice: None,
            import_notice_until: 0.0,
            pending_import_paths: Vec::new(),
            external_open: None,
            external_video: None,
            refresh_after_index: false,
            screenshot: None,
            theme_mode,
            renderer_preference,
            active_renderer,
            renderer_fallback,
            settings_open: false,
            settings_progress: 0.0,
            settings_last_frame: 0.0,
            settings_tab: ui::settings::SettingsTab::General,
            settings_confirm: None,
            settings_notice: None,
            location_rx: None,
            location_scan_cancel: None,
            location_scanning: false,
            thumbs: ThumbService::new(ctx),
            thumb_textures: HashMap::new(),
            thumb_failed: HashSet::new(),
            thumb_cloud: HashSet::new(),
            thumb_cloud_failed: HashSet::new(),
            visible_cloud: HashSet::new(),
            visible_local: HashSet::new(),
            viewer_loader: ViewerLoader::new(ctx),
            viewer_textures: HashMap::new(),
            raw_base: None,
            edit_base: None,
            viewer_lru: Vec::new(),
            viewer: None,
            video_viewer: None,
            frame: 0,
            window_focused: false,
            layout: None,
            layout_key: (0, 0),
            timeline: ui::timeline::TimelineState::default(),
        };
        app.update_offline_libraries();
        app.rebuild_search_text();
        app.recompute_filter();
        if let Some(path) = util::launch_file() {
            if util::is_video_path(&path) {
                crate::logging::info(format!(
                    "opening video from command line: {}",
                    path.display()
                ));
                let photo = photo_from_file(&path);
                app.external_video = Some(photo.clone());
                let index = match app.videos.iter().position(|v| v.key() == photo.key()) {
                    Some(index) => {
                        app.videos[index] = photo;
                        index
                    }
                    None => {
                        app.videos.push(photo);
                        app.videos.len() - 1
                    }
                };
                let video = app.videos[index].clone();
                app.open_video_at(ctx, vec![video], 0);
            } else {
                crate::logging::info(format!(
                    "opening image from command line: {}",
                    path.display()
                ));
                app.external_open = Some(photo_from_file(&path));
                app.open_external_image(ctx, path);
            }
        }
        app
    }

    /// Start the work that is not needed for the first frame: cached location
    /// points, iCloud favorites and the index refresh. It starts after the
    /// first frame is drawn, so the window opens without disk and CPU load.
    fn start_startup_background(&mut self, ctx: &Context) {
        let store = self.location_store.clone();
        let thread_ctx = ctx.clone();
        let (tx, rx) = channel();
        self.locations_rx = Some(rx);
        let _ = std::thread::Builder::new()
            .name("bunnery-locations-load".to_string())
            .spawn(move || {
                let points = store.points();
                let generation = store.generation();
                let _ = tx.send((points, generation));
                thread_ctx.request_repaint();
            });

        let (tx, rx) = channel::<HashSet<String>>();
        self.icloud_rx = Some(rx);
        let shared = self.icloud_favorites_shared.clone();
        let thread_ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("bunnery-icloud-favorites".to_string())
            .spawn(move || {
                let favorites = crate::icloud::load_favorites();
                shared.set(favorites.clone());
                let _ = tx.send(favorites);
                thread_ctx.request_repaint();
            });

        self.start_refresh(ctx);
    }

    /// Rebuild the index in the background. The Windows Search index is tried
    /// first; the local scan is the fallback.
    pub fn start_refresh(&mut self, ctx: &Context) {
        self.start_refresh_with_imports(ctx, Vec::new());
    }

    /// Rebuild the index, including the given imported files read from disk.
    /// If a refresh is already running, a new refresh with these files starts
    /// when it ends.
    fn start_refresh_with_imports(&mut self, ctx: &Context, mut imported: Vec<PathBuf>) {
        if self.indexing {
            if !imported.is_empty() {
                self.pending_import_paths.extend(imported);
                self.refresh_after_index = true;
            }
            return;
        }
        if !self.pending_import_paths.is_empty() {
            imported.append(&mut self.pending_import_paths);
        }
        self.refresh_after_index = false;
        self.indexing = true;
        self.progress_found = 0;
        self.index_error = None;
        // The map list stores item indices, which an index refresh changes.
        self.map.dismiss_bubble();

        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = cancel.clone();

        let (tx, rx) = channel();
        self.index_rx = Some(rx);

        let store = self.store.clone();
        let location_store = self.location_store.clone();
        let roots = self.roots.clone();
        let shared_favorites = self.icloud_favorites_shared.clone();
        let thread_ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("bunnery-indexer".to_string())
            .spawn(move || {
                index::build_index(
                    &store,
                    &roots,
                    &imported,
                    &location_store,
                    shared_favorites,
                    &cancel,
                    &tx,
                );
                thread_ctx.request_repaint();
            });
        if let Err(e) = spawned {
            crate::logging::warn(format!("could not start the indexer: {e}"));
            self.indexing = false;
            self.index_rx = None;
            self.index_error = Some(format!("The photo index could not start: {e}"));
        }
        ctx.request_repaint();
    }

    /// Show the folder picker, then copy the chosen folders' photos and videos
    /// into `Pictures\Imported` in the background.
    pub fn import_from_folders(&mut self, ctx: &Context) {
        if self.importing {
            return;
        }
        let folders = match import::pick_folders() {
            Ok(folders) => folders,
            Err(e) => {
                crate::logging::warn(format!("import: {e}"));
                self.show_import_notice(ctx, e);
                return;
            }
        };
        if folders.is_empty() {
            return;
        }
        let (tx, rx) = channel();
        self.import_rx = Some(rx);
        self.importing = true;
        self.import_progress = (0, 0);
        self.import_notice = None;
        import::start_import(folders, tx);
        ctx.request_repaint();
    }

    fn show_import_notice(&mut self, ctx: &Context, message: String) {
        crate::logging::info(message.clone());
        self.import_notice = Some(message);
        self.import_notice_until = ctx.input(|i| i.time) + 8.0;
    }

    /// Open the native Windows screenshot tool. The screenshot folder and the
    /// clipboard are checked until the capture comes back.
    pub fn start_screenshot(&mut self, ctx: &Context) {
        if self.importing {
            return;
        }
        let known_files = crate::screenshot::snapshot_files();
        let clipboard_seq = crate::screenshot::clipboard_sequence();
        match crate::screenshot::launch_native_screenshot() {
            Ok(()) => {
                self.screenshot = Some(ScreenshotCapture {
                    started: Instant::now(),
                    known_files,
                    clipboard_seq,
                    candidate: None,
                    clipboard_changed_at: None,
                    overlay_seen: false,
                    overlay_gone_at: None,
                });
                self.import_notice = Some("Choose an area to capture…".to_string());
                self.import_notice_until = ctx.input(|i| i.time) + 30.0;
                crate::logging::info("screenshot: opened the Windows Snipping Tool");
                ctx.request_repaint();
            }
            Err(error) => {
                crate::logging::warn(format!("screenshot: {error}"));
                self.show_import_notice(
                    ctx,
                    format!("Could not open the screenshot tool: {error}"),
                );
            }
        }
    }

    fn poll_screenshot(&mut self, ctx: &Context) {
        let mut completed: Option<PathBuf> = None;
        let mut canceled = false;
        if let Some(capture) = self.screenshot.as_mut() {
            if let Some(path) = crate::screenshot::find_new_screenshot(&capture.known_files)
                && let Ok(meta) = std::fs::metadata(&path)
            {
                let size = meta.len();
                if size > 0 {
                    let stable = capture
                        .candidate
                        .as_ref()
                        .is_some_and(|(old_path, old_size)| *old_path == path && *old_size == size);
                    if stable {
                        completed = Some(path);
                    } else {
                        capture.candidate = Some((path, size));
                    }
                }
            }
            if completed.is_none() {
                let sequence = crate::screenshot::clipboard_sequence();
                if sequence != capture.clipboard_seq {
                    let changed_at = *capture
                        .clipboard_changed_at
                        .get_or_insert_with(Instant::now);
                    if changed_at.elapsed() >= Duration::from_millis(700)
                        && crate::screenshot::find_new_screenshot(&capture.known_files).is_none()
                        && let Ok(Some(path)) =
                            crate::screenshot::save_clipboard_image_to_pictures()
                    {
                        completed = Some(path);
                    }
                }
                if completed.is_none() {
                    if crate::screenshot::snipping_overlay_visible() {
                        capture.overlay_seen = true;
                        capture.overlay_gone_at = None;
                    } else if capture.overlay_seen {
                        let gone_at = *capture.overlay_gone_at.get_or_insert_with(Instant::now);
                        if gone_at.elapsed() >= Duration::from_millis(800) {
                            canceled = true;
                        }
                    }
                }
                if completed.is_none() && capture.started.elapsed() >= Duration::from_secs(180) {
                    canceled = true;
                }
            }
        }
        if let Some(path) = completed {
            self.screenshot = None;
            self.open_external_image(ctx, path);
        } else if canceled {
            self.screenshot = None;
            self.show_import_notice(ctx, "Screenshot canceled.".to_string());
        }
        if self.screenshot.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn open_external_image(&mut self, ctx: &Context, path: PathBuf) {
        crate::logging::info(format!("external image: opened {}", path.display()));
        let photo = photo_from_file(&path);
        let key = photo.key();
        let index = if let Some(existing) = self.photos.iter().position(|p| p.key() == key) {
            self.photos[existing] = photo;
            existing
        } else {
            self.photos.push(photo);
            self.photos.len() - 1
        };
        self.rebuild_search_text();
        self.recompute_filter();
        let mut position = self.filtered.iter().position(|&item| item == index);
        if position.is_none() {
            let has_photo_list = matches!(
                self.tab,
                Tab::Gallery | Tab::Local | Tab::Cloud | Tab::Favorites
            ) || (self.tab == Tab::Albums && self.open_album.is_some());
            if has_photo_list {
                self.tab = Tab::Gallery;
                self.open_album = None;
                self.query.clear();
                self.clear_filters();
                self.recompute_filter();
                position = self.filtered.iter().position(|&item| item == index);
            }
        }
        let fallback = position.is_none();
        let position = position.unwrap_or(0);
        self.scroll_generation += 1;
        self.scroll_to_top = true;
        self.timeline.reset(self.scroll_generation);
        self.filter_open = false;
        self.view_open = false;
        self.create_open = false;
        if fallback {
            self.open_viewer_list(ctx, vec![index], 0);
        } else {
            self.open_viewer(ctx, position);
        }
        if let Some(viewer) = self.viewer.as_mut() {
            viewer.left_panel_open = true;
        }
    }

    fn poll_import(&mut self, ctx: &Context) {
        let mut finished: Option<ImportSummary> = None;
        if let Some(rx) = &self.import_rx {
            loop {
                match rx.try_recv() {
                    Ok(ImportEvent::Progress { done, total }) => {
                        self.import_progress = (done, total);
                    }
                    Ok(ImportEvent::Finished(summary)) => {
                        finished = Some(summary);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.importing = false;
                        self.import_rx = None;
                        break;
                    }
                }
            }
        }
        if let Some(summary) = finished {
            self.importing = false;
            self.import_rx = None;
            let message = if summary.copied > 0 {
                let mut text = format!(
                    "Imported {} {}",
                    util::format_count(summary.copied),
                    if summary.copied == 1 { "item" } else { "items" }
                );
                if summary.failed > 0 {
                    text.push_str(&format!(", {} failed", summary.failed));
                }
                text.push_str(" into Pictures\\Imported");
                text
            } else if summary.failed > 0 {
                format!(
                    "Import failed for {} {}",
                    summary.failed,
                    if summary.failed == 1 { "item" } else { "items" }
                )
            } else if let Some(first) = summary.errors.first() {
                format!("Import: {first}")
            } else {
                "No photos or videos found in the selected folder.".to_string()
            };
            if summary.copied > 0 && !summary.errors.is_empty() {
                crate::logging::warn(format!("import: {}", summary.errors[0]));
            }
            self.show_import_notice(ctx, message);
            if summary.copied > 0 {
                // Index the new files so they appear in the gallery. Pass the
                // copied paths so the refresh reads them from disk directly and
                // does not depend on Windows Search having indexed them.
                self.start_refresh_with_imports(ctx, summary.copied_paths);
            }
        }
        if self.importing {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
        if self.import_notice.is_some() {
            if ctx.input(|i| i.time) < self.import_notice_until {
                ctx.request_repaint_after(Duration::from_millis(250));
            } else {
                self.import_notice = None;
            }
        }
    }

    fn rebuild_search_text(&mut self) {
        let mut years: Vec<i32> = self
            .photos
            .iter()
            .chain(self.videos.iter())
            .map(|item| util::local_year(item.timeline_time()))
            .filter(|&year| year >= 1900)
            .collect();
        years.sort_unstable_by(|a, b| b.cmp(a));
        years.dedup();
        self.years = years;
        self.albums_dirty = true;
    }

    /// Rebuild the album list only when it is first needed.
    pub fn ensure_albums(&mut self) {
        if self.albums_dirty {
            self.albums_dirty = false;
            self.rebuild_albums();
        }
    }

    /// Group photos and videos by their folder. Each folder becomes an album.
    fn rebuild_albums(&mut self) {
        use std::collections::HashMap;
        let roots = self.roots.clone();
        let mut map: HashMap<String, AlbumInfo> = HashMap::new();
        let mut folder_keys: HashMap<&std::path::Path, String> = HashMap::new();
        for (index, photo) in self.photos.iter().enumerate() {
            let Some(parent) = photo.path.parent() else {
                continue;
            };
            let key = folder_keys
                .entry(parent)
                .or_insert_with(|| util::path_key(parent));
            if let Some(entry) = map.get_mut(key.as_str()) {
                entry.count += 1;
            } else {
                let key = key.clone();
                map.insert(
                    key.clone(),
                    AlbumInfo {
                        key,
                        name: album_name(parent, &roots),
                        count: 1,
                        cover: AlbumCover::Photo(index),
                    },
                );
            }
        }
        for (index, video) in self.videos.iter().enumerate() {
            let Some(parent) = video.path.parent() else {
                continue;
            };
            let key = folder_keys
                .entry(parent)
                .or_insert_with(|| util::path_key(parent));
            if let Some(entry) = map.get_mut(key.as_str()) {
                entry.count += 1;
            } else {
                let key = key.clone();
                map.insert(
                    key.clone(),
                    AlbumInfo {
                        key,
                        name: album_name(parent, &roots),
                        count: 1,
                        cover: AlbumCover::Video(index),
                    },
                );
            }
        }
        let mut list: Vec<(AlbumInfo, String)> = map
            .into_values()
            .map(|album| {
                let sort_name = album.name.to_lowercase();
                (album, sort_name)
            })
            .collect();
        list.sort_by(|(a, a_sort), (b, b_sort)| {
            b.count.cmp(&a.count).then_with(|| a_sort.cmp(b_sort))
        });
        self.albums = list.into_iter().map(|(album, _)| album).collect();
    }

    /// True when one item passes the active Filter options. The current time
    /// is passed in so hot loops can read the clock once.
    pub fn passes_filters_at(&self, photo: &Photo, is_video: bool, now_ms: i64) -> bool {
        if is_video && self.kind_filter == KindFilter::Photos {
            return false;
        }
        if !is_video && self.kind_filter == KindFilter::Videos {
            return false;
        }
        if !self.date_filter.matches(photo.timeline_time(), now_ms) {
            return false;
        }
        if self.favorites_only && self.rating_of(photo) != Rating::Favorite {
            return false;
        }
        if self.with_location_only && !self.locations.contains_key(&photo.key()) {
            return false;
        }
        match self.source_filter {
            SourceFilter::All => true,
            SourceFilter::Local => crate::cloud::provider_for(&photo.path).is_none(),
            SourceFilter::Cloud => crate::cloud::provider_for(&photo.path).is_some(),
        }
    }

    pub fn active_filter_count(&self) -> usize {
        let mut count = 0;
        if self.kind_filter != KindFilter::All {
            count += 1;
        }
        if self.date_filter != DateFilter::Any {
            count += 1;
        }
        if self.favorites_only {
            count += 1;
        }
        if self.with_location_only {
            count += 1;
        }
        if self.source_filter != SourceFilter::All {
            count += 1;
        }
        count
    }

    pub fn clear_filters(&mut self) {
        self.kind_filter = KindFilter::All;
        self.date_filter = DateFilter::Any;
        self.favorites_only = false;
        self.with_location_only = false;
        self.source_filter = SourceFilter::All;
    }

    /// Apply changed filter options and start again from the top of the grid.
    pub fn filter_changed(&mut self, ctx: &Context) {
        self.recompute_filter();
        self.scroll_generation += 1;
        self.scroll_to_top = true;
        self.timeline.reset(self.scroll_generation);
        ctx.request_repaint();
    }

    /// Clear Bunnery's stored photo list, ratings and cleared favorites, then
    /// build the index again. Photo files and their EXIF ratings are kept.
    pub fn reset_index_database(&mut self, ctx: &Context) -> Result<(), String> {
        self.cancel.store(true, Ordering::Relaxed);
        self.indexing = false;
        self.index_rx = None;
        if let Err(e) = self.store.reset_content() {
            self.index_error = Some(format!("The photo index could not be reset: {e}"));
            ctx.request_repaint();
            return Err(e.to_string());
        }
        self.index_error = None;
        self.source = None;
        self.close_viewer();
        self.photos.clear();
        self.videos.clear();
        self.duplicates = crate::duplicates::DuplicateIndex::default();
        self.ratings.clear();
        self.cleared_favorites.clear();
        self.hidden.clear();
        self.clear_selection();
        self.delete_confirm = None;
        self.thumb_failed.clear();
        self.thumb_cloud.clear();
        self.thumb_cloud_failed.clear();
        self.open_album = None;
        self.rebuild_search_text();
        self.recompute_filter();
        self.layout = None;
        self.scroll_generation += 1;
        self.scroll_to_top = true;
        self.timeline.reset(self.scroll_generation);
        self.start_refresh(ctx);
        crate::logging::info("maintenance: reset the photo index database");
        Ok(())
    }

    /// Clear stored thumbnails in the background and drop the textures shown
    /// in the grid.
    pub fn clear_thumbnail_cache(&mut self) -> Result<(), String> {
        self.thumbs.clear_cache()?;
        self.thumb_textures.clear();
        self.thumb_failed.clear();
        self.thumb_cloud.clear();
        self.thumb_cloud_failed.clear();
        self.visible_local.clear();
        self.visible_cloud.clear();
        self.layout = None;
        self.filter_generation += 1;
        crate::logging::info("maintenance: started clearing the thumbnail cache");
        Ok(())
    }

    /// Kind of added library that holds this path, when the library gets a
    /// marker on gallery tiles.
    pub fn library_marker(&self, path: &std::path::Path) -> Option<LibraryKind> {
        library::kind_for(&self.libraries, path).filter(|kind| kind.has_marker())
    }

    /// Kind of added library that holds this path, including local libraries.
    pub fn library_kind(&self, path: &std::path::Path) -> Option<LibraryKind> {
        library::kind_for(&self.libraries, path)
    }

    /// Message for a missing file, with a hint to reconnect an external drive
    /// or network share when the path belongs to one.
    pub fn unavailable_message(&self, path: &std::path::Path) -> Option<String> {
        if path.exists() {
            return None;
        }
        let text = path.to_string_lossy();
        let network_path = text.starts_with("\\\\") || text.starts_with("//");
        match self.library_kind(path) {
            Some(LibraryKind::External) => Some(
                "The external drive is not connected. Reconnect the drive to view this item."
                    .to_string(),
            ),
            Some(LibraryKind::Network) => Some(
                "The network share is not available. Reconnect the network share to view this item."
                    .to_string(),
            ),
            Some(LibraryKind::Local) => Some(
                "This file is not available. It may have been moved or deleted.".to_string(),
            ),
            None if network_path => Some(
                "The network share is not available. Reconnect the network share to view this item."
                    .to_string(),
            ),
            None => Some(
                "This file is not available. Reconnect the drive or network share, or check that the file still exists."
                    .to_string(),
            ),
        }
    }

    /// Open a video inside Bunnery, using the current view as its playlist.
    pub fn open_video_viewer(&mut self, ctx: &Context, video_index: usize) {
        let video_index = self.canonical_video_index(video_index);
        let Some(video) = self.videos.get(video_index).cloned() else {
            return;
        };
        if let Some(message) = self.unavailable_message(&video.path) {
            self.show_import_notice(ctx, message);
            return;
        }
        let playlist_indices: Vec<usize> = if self.group_duplicates {
            let mut seen = HashSet::new();
            self.filtered_videos
                .iter()
                .map(|&index| self.canonical_video_index(index))
                .filter(|index| seen.insert(*index))
                .collect()
        } else {
            self.filtered_videos.clone()
        };
        let playlist: Vec<Photo> = playlist_indices
            .into_iter()
            .filter_map(|index| self.videos.get(index).cloned())
            .collect();
        if let Some(pos) = playlist.iter().position(|item| item.key() == video.key()) {
            self.open_video_at(ctx, playlist, pos);
        } else {
            self.open_video_at(ctx, vec![video], 0);
        }
    }

    fn open_video_at(&mut self, ctx: &Context, playlist: Vec<Photo>, pos: usize) {
        let Some(video) = playlist.get(pos) else {
            return;
        };
        if let Some(message) = self.unavailable_message(&video.path) {
            self.show_import_notice(ctx, message);
            return;
        }
        if self.viewer.is_some() {
            self.close_viewer();
        }
        self.settings_open = false;
        self.filter_open = false;
        self.view_open = false;
        self.create_open = false;
        let (prev_fullscreen, prev_shuffle, prev_repeat, prev_volume, prev_muted) =
            match self.video_viewer.take() {
                Some(old) => {
                    let values = (
                        old.fullscreen,
                        old.shuffle,
                        old.repeat,
                        old.status.volume,
                        old.status.muted,
                    );
                    drop(old);
                    values
                }
                None => (false, false, false, 1.0, false),
            };
        let player = crate::video::VideoPlayer::open(video.path.clone(), ctx.clone());
        player.set_volume(prev_volume);
        player.set_muted(prev_muted);
        let status = player.status();
        let now = ctx.input(|i| i.time);
        self.video_viewer = Some(VideoViewerState {
            playlist,
            pos,
            player,
            texture: None,
            status,
            fullscreen: prev_fullscreen,
            shuffle: prev_shuffle,
            repeat: prev_repeat,
            was_ended: false,
            last_activity: now,
            menu_open: false,
            show_info: false,
            seek_dragging: false,
            volume_dragging: false,
            click_feedback: None,
        });
        ctx.request_repaint();
    }

    pub fn step_video_viewer(&mut self, ctx: &Context, delta: i32) {
        let Some(viewer) = self.video_viewer.as_ref() else {
            return;
        };
        let len = viewer.playlist.len();
        if len == 0 {
            return;
        }
        let target = if viewer.shuffle && len > 1 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos() as usize + d.as_secs() as usize)
                .unwrap_or(0);
            let mut next = nanos.wrapping_mul(1_103_515_245).wrapping_add(12_345) % len;
            if next == viewer.pos {
                next = (next + 1) % len;
            }
            next
        } else {
            let raw = viewer.pos as i64 + delta as i64;
            if raw < 0 {
                if viewer.repeat {
                    len - 1
                } else {
                    return;
                }
            } else if raw as usize >= len {
                if viewer.repeat {
                    0
                } else {
                    return;
                }
            } else {
                raw as usize
            }
        };
        let playlist = viewer.playlist.clone();
        self.open_video_at(ctx, playlist, target);
    }

    pub fn close_video_viewer(&mut self, ctx: &Context) {
        if let Some(viewer) = self.video_viewer.take()
            && viewer.fullscreen
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        ctx.request_repaint();
    }

    pub fn toggle_video_favorite_current(&mut self) {
        let key = {
            let Some(viewer) = self.video_viewer.as_ref() else {
                return;
            };
            let Some(video) = viewer.playlist.get(viewer.pos) else {
                return;
            };
            video.key()
        };
        if let Some(index) = self.videos.iter().position(|item| item.key() == key) {
            self.toggle_video_favorite(index);
        }
    }

    pub fn poll_video_viewer(&mut self, ctx: &Context) {
        let Some(viewer) = self.video_viewer.as_mut() else {
            return;
        };
        viewer.status = viewer.player.status();
        let just_ended = viewer.status.ended && !viewer.was_ended;
        viewer.was_ended = viewer.status.ended;
        if just_ended && viewer.repeat && viewer.status.error.is_none() {
            viewer.player.toggle_play();
            viewer.status = viewer.player.status();
            viewer.was_ended = false;
        }
        if let Some(frame) = viewer.player.take_frame() {
            if let Some(texture) = viewer.texture.as_mut() {
                texture.set(frame, TextureOptions::LINEAR);
            } else {
                viewer.texture =
                    Some(ctx.load_texture("video-frame", frame, TextureOptions::LINEAR));
            }
        }
        if viewer.status.playing {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }

    /// Show the folder picker and add the chosen folders as libraries.
    pub fn add_libraries_from_dialog(&mut self, ctx: &Context) {
        match crate::import::pick_library_folders() {
            Ok(folders) if !folders.is_empty() => self.add_library_folders(ctx, folders),
            Ok(_) => {}
            Err(e) => self.settings_notice = Some(e),
        }
    }

    /// Add folders as libraries, save them, and refresh the index.
    pub fn add_library_folders(&mut self, ctx: &Context, folders: Vec<PathBuf>) {
        let mut added = 0usize;
        for folder in folders {
            if !folder.is_dir() {
                continue;
            }
            if self
                .roots
                .iter()
                .any(|root| util::path_key(root) == util::path_key(&folder))
            {
                continue;
            }
            let kind = library::detect_kind(&folder);
            let library = Library { path: folder, kind };
            if let Err(e) = self.store.add_library(&library) {
                crate::logging::warn(format!("could not save the library: {e}"));
                self.settings_notice = Some(format!("Could not save the library: {e}"));
                continue;
            }
            crate::logging::info(format!(
                "library added: {} ({})",
                library.path.display(),
                library.kind.label()
            ));
            self.libraries.push(library);
            added += 1;
        }
        if added == 0 {
            self.settings_notice = Some(
                "No new library was added. The folder may already be in the library.".to_string(),
            );
            return;
        }
        self.refresh_roots();
        self.update_offline_libraries();
        self.albums_dirty = true;
        self.settings_notice = Some(format!(
            "Added {added} {}. The index is updating.",
            if added == 1 { "library" } else { "libraries" }
        ));
        self.refresh_after_change(ctx);
    }

    /// Remove a library folder and refresh the index without its files.
    pub fn remove_library(&mut self, path: &std::path::Path, ctx: &Context) -> Result<(), String> {
        self.store.remove_library(path).map_err(|e| e.to_string())?;
        let key = util::path_key(path);
        // Close the viewer when it shows a photo from the removed library,
        // and leave an open album that belonged to the library.
        let viewer_removed = self.viewer.as_ref().is_some_and(|viewer| {
            self.viewer_photo_index(viewer)
                .and_then(|photo_index| self.photos.get(photo_index))
                .is_some_and(|photo| library::key_is_under(&util::path_key(&photo.path), path))
        });
        if viewer_removed {
            self.close_viewer();
            self.show_import_notice(
                ctx,
                "The library was removed. The open photo was closed.".to_string(),
            );
        }
        if self
            .open_album
            .as_ref()
            .is_some_and(|(folder, _)| library::key_is_under(folder, path))
        {
            self.open_album = None;
        }
        self.libraries
            .retain(|library| util::path_key(&library.path) != key);
        self.refresh_roots();
        self.update_offline_libraries();
        self.albums_dirty = true;
        self.refresh_after_change(ctx);
        crate::logging::info(format!("library removed: {}", path.display()));
        Ok(())
    }

    fn refresh_roots(&mut self) {
        self.roots = build_roots(&self.libraries);
    }

    /// Save the theme choice and apply it at once.
    pub fn set_theme_mode(&mut self, ctx: &Context, mode: ThemeMode) {
        self.theme_mode = mode;
        self.store.set_meta("theme_mode", mode.key());
        ui::theme::apply(ctx, mode);
    }

    /// Save the renderer choice. It takes effect on the next start.
    pub fn set_renderer_preference(&mut self, backend: GraphicsBackend) {
        if self.renderer_preference == backend {
            return;
        }
        self.renderer_preference = backend;
        self.store.set_meta("renderer", backend.key());
    }

    /// Current sidebar status, with the tooltip text that describes it.
    pub fn status(&self) -> AppStatus {
        status_for(
            self.indexing,
            self.progress_found,
            self.index_error.as_deref(),
            &self.offline_libraries,
            self.source,
        )
    }

    /// Remember which added library folders are unavailable, for the sidebar status.
    fn update_offline_libraries(&mut self) {
        self.offline_libraries = self
            .libraries
            .iter()
            .filter(|library| !library.path.is_dir())
            .map(|library| library.path.to_string_lossy().into_owned())
            .collect();
    }

    fn poll_locations(&mut self, ctx: &Context) {
        let Some(rx) = &self.locations_rx else {
            return;
        };
        match rx.try_recv() {
            Ok((points, generation)) => {
                self.locations_rx = None;
                if generation == self.location_store.generation() {
                    let loaded = points.len();
                    for (key, point) in points {
                        self.locations.entry(key).or_insert(point);
                    }
                    crate::logging::info(format!(
                        "loaded {loaded} cached locations ({} ms)",
                        crate::logging::startup_ms()
                    ));
                    if self.with_location_only {
                        self.recompute_filter();
                    }
                    ctx.request_repaint();
                } else {
                    crate::logging::warn("ignored cached locations from an older database state");
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.locations_rx = None;
            }
        }
    }

    fn refresh_after_change(&mut self, ctx: &Context) {
        if self.indexing {
            self.refresh_after_index = true;
        } else {
            self.start_refresh(ctx);
        }
        ctx.request_repaint();
    }

    /// Clear the location database, then quickly read EXIF locations from the
    /// indexed files on local drives in the background.
    pub fn reset_location_database(&mut self, ctx: &Context) -> Result<(), String> {
        if self.location_scanning {
            return Err("A location scan is already running.".to_string());
        }
        // Invalidate any refresh that is in flight before the old rows are
        // cleared, so its result cannot be applied after this reset.
        self.location_store.begin_reset();
        self.locations.clear();
        self.recompute_filter();
        let mut files: Vec<crate::location::LocationFile> = Vec::new();
        for item in self.photos.iter().chain(self.videos.iter()) {
            if !crate::location::can_have_exif_location(&item.path) {
                continue;
            }
            if self.library_kind(&item.path) == Some(LibraryKind::Network)
                || crate::cloud::is_online_only(&item.path)
            {
                continue;
            }
            files.push((item.key(), item.path.clone(), item.date_modified, item.size));
        }
        let store = self.location_store.clone();
        self.start_location_scan(ctx, move |cancel| {
            crate::location::regenerate_locations(&store, &files, cancel)
        });
        crate::logging::info("maintenance: started to regenerate the location database");
        Ok(())
    }

    /// Walk all library folders (local, external and network) and read EXIF
    /// location data from the files in the background.
    pub fn scan_libraries_for_locations(&mut self, ctx: &Context) -> Result<(), String> {
        if self.location_scanning {
            return Err("A location scan is already running.".to_string());
        }
        let roots: Vec<PathBuf> = self
            .roots
            .iter()
            .filter(|root| root.is_dir())
            .cloned()
            .collect();
        if roots.is_empty() {
            return Err("There are no library folders to scan.".to_string());
        }
        let store = self.location_store.clone();
        self.start_location_scan(ctx, move |cancel| {
            crate::location::scan_libraries_and_apply(&store, &roots, cancel)
        });
        crate::logging::info("maintenance: started a location scan of library folders");
        Ok(())
    }

    fn start_location_scan<F>(&mut self, ctx: &Context, work: F)
    where
        F: FnOnce(&AtomicBool) -> crate::location::LocationScanDone + Send + 'static,
    {
        let cancel = Arc::new(AtomicBool::new(false));
        self.location_scan_cancel = Some(cancel.clone());
        let (tx, rx) = channel();
        self.location_rx = Some(rx);
        self.location_scanning = true;
        self.settings_notice = Some("Scanning for location data…".to_string());
        let thread_ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("bunnery-location-scan".to_string())
            .spawn(move || {
                let done = work(&cancel);
                let _ = tx.send(done);
                thread_ctx.request_repaint();
            });
        if let Err(e) = spawned {
            self.location_scanning = false;
            self.location_rx = None;
            self.location_scan_cancel = None;
            self.settings_notice = Some(format!("Could not start the location scan: {e}"));
        }
        ctx.request_repaint();
    }

    fn poll_location_scan(&mut self, ctx: &Context) {
        let Some(rx) = &self.location_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(done) => {
                self.location_rx = None;
                self.location_scan_cancel = None;
                self.location_scanning = false;
                if done.generation == self.location_store.generation() {
                    crate::location::apply_location_points(
                        &mut self.locations,
                        done.replaces,
                        done.points,
                    );
                    self.recompute_filter();
                } else {
                    crate::logging::warn(
                        "ignored a location scan result from an older database state",
                    );
                }
                let message = match done.error {
                    Some(error) => error,
                    None => format!(
                        "Location scan finished: {} {} checked, {} {} found.",
                        util::format_count(done.scanned),
                        if done.scanned == 1 { "file" } else { "files" },
                        util::format_count(done.found),
                        if done.found == 1 {
                            "location"
                        } else {
                            "locations"
                        }
                    ),
                };
                crate::logging::info(message.clone());
                self.settings_notice = Some(message.clone());
                self.show_import_notice(ctx, message);
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(200));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.location_rx = None;
                self.location_scan_cancel = None;
                self.location_scanning = false;
            }
        }
    }

    /// Apply changed view options (tile size or grid style) and save them.
    pub fn view_changed(&mut self, ctx: &Context) {
        self.layout = None;
        self.filter_generation += 1;
        self.store.set_meta(
            "view_mode",
            match self.view_mode {
                ViewMode::Square => "square",
                ViewMode::River => "river",
                ViewMode::Fill => "fill",
            },
        );
        self.store
            .set_meta("tile_size", &format!("{:.0}", self.tile_size));
        ctx.request_repaint();
    }

    /// Turn grouping of identical cloud and local files on or off.
    pub fn set_group_duplicates(&mut self, ctx: &Context, enabled: bool) {
        if self.group_duplicates == enabled {
            return;
        }
        self.group_duplicates = enabled;
        self.store
            .set_meta("group_duplicates", if enabled { "1" } else { "0" });
        self.layout = None;
        self.recompute_filter();
        ctx.request_repaint();
    }

    /// Cloud provider of a grouped item, or `None` when it is not grouped.
    pub fn duplicate_provider_for_key(&self, key: &str) -> Option<crate::cloud::CloudProvider> {
        if self.group_duplicates {
            self.duplicates
                .group_for_key(key)
                .map(|group| group.provider)
        } else {
            None
        }
    }

    /// Preferred local photo index for a duplicate member index.
    pub fn canonical_photo_index(&self, index: usize) -> usize {
        if !self.group_duplicates {
            return index;
        }
        let Some(photo) = self.photos.get(index) else {
            return index;
        };
        let key = photo.key();
        let canonical = self.duplicates.canonical_key(&key);
        if canonical == key {
            return index;
        }
        self.photos
            .iter()
            .position(|candidate| candidate.key() == canonical)
            .unwrap_or(index)
    }

    /// Preferred local video index for a duplicate member index.
    pub fn canonical_video_index(&self, index: usize) -> usize {
        if !self.group_duplicates {
            return index;
        }
        let Some(video) = self.videos.get(index) else {
            return index;
        };
        let key = video.key();
        let canonical = self.duplicates.canonical_key(&key);
        if canonical == key {
            return index;
        }
        self.videos
            .iter()
            .position(|candidate| candidate.key() == canonical)
            .unwrap_or(index)
    }

    /// Apply the active tab, the search query and the Filter options to the
    /// photo and video lists.
    pub fn recompute_filter(&mut self) {
        self.needs_refilter = false;
        self.filter_generation += 1;
        let query = self.query.trim().to_lowercase();
        self.filtered.clear();
        self.favorite_items.clear();
        self.album_items.clear();
        self.gallery_items.clear();
        match self.tab {
            Tab::Gallery => self.filtered.extend(0..self.photos.len()),
            Tab::Local => {
                for (index, photo) in self.photos.iter().enumerate() {
                    if crate::cloud::provider_for(&photo.path).is_none() {
                        self.filtered.push(index);
                    }
                }
            }
            Tab::Cloud => {
                for (index, photo) in self.photos.iter().enumerate() {
                    if crate::cloud::provider_for(&photo.path).is_some() {
                        self.filtered.push(index);
                    }
                }
            }
            Tab::Favorites => {
                for (index, photo) in self.photos.iter().enumerate() {
                    let key = photo.key();
                    let rating = self.ratings.get(&key).copied().unwrap_or_else(|| {
                        if self.icloud_favorites.contains(&key)
                            && !self.cleared_favorites.contains(&key)
                        {
                            Rating::Favorite
                        } else {
                            Rating::Unrated
                        }
                    });
                    if rating == Rating::Favorite {
                        self.filtered.push(index);
                    }
                }
            }
            Tab::Albums => {
                if let Some((folder, _)) = &self.open_album {
                    for (index, photo) in self.photos.iter().enumerate() {
                        let parent = photo.path.parent().map(util::path_key).unwrap_or_default();
                        if parent == *folder {
                            self.filtered.push(index);
                        }
                    }
                }
            }
            Tab::Videos | Tab::Map => {}
        }
        if !query.is_empty() {
            let photos = &self.photos;
            self.filtered
                .retain(|&index| item_matches_query(&photos[index], &query));
        }

        let now_ms = chrono::Local::now().timestamp_millis();
        let kind_photos = self.kind_filter != KindFilter::Videos;
        let kind_videos = self.kind_filter != KindFilter::Photos;
        let date_filter = self.date_filter;
        let favorites_only = self.favorites_only;
        let with_location_only = self.with_location_only;
        let source_filter = self.source_filter;

        let mut photo_indices = std::mem::take(&mut self.filtered);
        if !kind_photos {
            photo_indices.clear();
        } else {
            let photos = &self.photos;
            let ratings = &self.ratings;
            let icloud_favorites = &self.icloud_favorites;
            let cleared_favorites = &self.cleared_favorites;
            let locations = &self.locations;
            let needs_key = favorites_only || with_location_only;
            photo_indices.retain(|&index| {
                let photo = &photos[index];
                if !date_filter.matches(photo.timeline_time(), now_ms) {
                    return false;
                }
                if needs_key {
                    let key = photo.key();
                    if favorites_only {
                        let rating = ratings.get(&key).copied().unwrap_or_else(|| {
                            if icloud_favorites.contains(&key) && !cleared_favorites.contains(&key)
                            {
                                Rating::Favorite
                            } else {
                                Rating::Unrated
                            }
                        });
                        if rating != Rating::Favorite {
                            return false;
                        }
                    }
                    if with_location_only && !locations.contains_key(&key) {
                        return false;
                    }
                }
                match source_filter {
                    SourceFilter::All => true,
                    SourceFilter::Local => crate::cloud::provider_for(&photo.path).is_none(),
                    SourceFilter::Cloud => crate::cloud::provider_for(&photo.path).is_some(),
                }
            });
        }
        self.filtered = photo_indices;

        let include_videos = match self.tab {
            Tab::Gallery | Tab::Videos | Tab::Favorites => true,
            Tab::Albums => self.open_album.is_some(),
            _ => false,
        };
        let mut video_indices: Vec<usize> = Vec::new();
        if include_videos && kind_videos {
            let videos = &self.videos;
            let ratings = &self.ratings;
            let icloud_favorites = &self.icloud_favorites;
            let cleared_favorites = &self.cleared_favorites;
            let locations = &self.locations;
            let needs_favorite_key = self.tab == Tab::Favorites || favorites_only;
            let needs_key = needs_favorite_key || with_location_only;
            for (index, video) in videos.iter().enumerate() {
                if !query.is_empty() && !item_matches_query(video, &query) {
                    continue;
                }
                let key = if needs_key { Some(video.key()) } else { None };
                let is_favorite = if needs_favorite_key {
                    let key = key.as_deref().unwrap_or_default();
                    ratings.get(key).copied().unwrap_or_else(|| {
                        if icloud_favorites.contains(key) && !cleared_favorites.contains(key) {
                            Rating::Favorite
                        } else {
                            Rating::Unrated
                        }
                    }) == Rating::Favorite
                } else {
                    false
                };
                if self.tab == Tab::Favorites && !is_favorite {
                    continue;
                }
                if self.tab == Tab::Albums {
                    // An open album holds the videos in its folder only.
                    match &self.open_album {
                        Some((folder, _)) => {
                            let parent =
                                video.path.parent().map(util::path_key).unwrap_or_default();
                            if parent != *folder {
                                continue;
                            }
                        }
                        None => continue,
                    }
                }
                if !date_filter.matches(video.timeline_time(), now_ms) {
                    continue;
                }
                if favorites_only && !is_favorite {
                    continue;
                }
                if with_location_only
                    && !key
                        .as_deref()
                        .is_some_and(|key| locations.contains_key(key))
                {
                    continue;
                }
                let source_ok = match source_filter {
                    SourceFilter::All => true,
                    SourceFilter::Local => crate::cloud::provider_for(&video.path).is_none(),
                    SourceFilter::Cloud => crate::cloud::provider_for(&video.path).is_some(),
                };
                if !source_ok {
                    continue;
                }
                video_indices.push(index);
            }
        }
        self.filtered_videos = video_indices;

        // Group identical cloud/local files as one item. The preferred local
        // file replaces every matching cloud copy in the view.
        if self.group_duplicates && self.tab != Tab::Albums && !self.duplicates.is_empty() {
            let mut canonical_photos: HashMap<String, usize> = HashMap::new();
            for (index, photo) in self.photos.iter().enumerate() {
                let key = photo.key();
                if self.duplicates.is_canonical(&key) {
                    canonical_photos.insert(key, index);
                }
            }
            let mut canonical_videos: HashMap<String, usize> = HashMap::new();
            for (index, video) in self.videos.iter().enumerate() {
                let key = video.key();
                if self.duplicates.is_canonical(&key) {
                    canonical_videos.insert(key, index);
                }
            }
            let mut seen = HashSet::new();
            let mut collapsed_photos = Vec::with_capacity(self.filtered.len());
            for index in self.filtered.drain(..) {
                let key = self.photos[index].key();
                let canonical = self.duplicates.canonical_key(&key);
                let target = if canonical == key {
                    index
                } else {
                    canonical_photos.get(canonical).copied().unwrap_or(index)
                };
                if seen.insert(target) {
                    collapsed_photos.push(target);
                }
            }
            self.filtered = collapsed_photos;
            let mut seen = HashSet::new();
            let mut collapsed_videos = Vec::with_capacity(self.filtered_videos.len());
            for index in self.filtered_videos.drain(..) {
                let key = self.videos[index].key();
                let canonical = self.duplicates.canonical_key(&key);
                let target = if canonical == key {
                    index
                } else {
                    canonical_videos.get(canonical).copied().unwrap_or(index)
                };
                if seen.insert(target) {
                    collapsed_videos.push(target);
                }
            }
            self.filtered_videos = collapsed_videos;
        }

        let mixed_view = self.tab == Tab::Favorites
            || self.tab == Tab::Gallery
            || (self.tab == Tab::Albums && self.open_album.is_some());
        if mixed_view {
            let mut items: Vec<FavoriteItem> =
                Vec::with_capacity(self.filtered.len() + self.filtered_videos.len());
            items.extend(self.filtered.iter().map(|&i| FavoriteItem::Photo(i)));
            items.extend(self.filtered_videos.iter().map(|&i| FavoriteItem::Video(i)));
            let photos = &self.photos;
            let videos = &self.videos;
            items.sort_by(|a, b| {
                let time =
                    favorite_time(*b, photos, videos).cmp(&favorite_time(*a, photos, videos));
                if time != std::cmp::Ordering::Equal {
                    return time;
                }
                let a_name = favorite_file_name(*a, photos, videos);
                let b_name = favorite_file_name(*b, photos, videos);
                a_name
                    .chars()
                    .flat_map(char::to_lowercase)
                    .cmp(b_name.chars().flat_map(char::to_lowercase))
            });
            match self.tab {
                Tab::Favorites => self.favorite_items = items,
                Tab::Gallery => self.gallery_items = items,
                _ => self.album_items = items,
            }
        }
        let visible: HashSet<u64> = self.visible_item_ids().into_iter().collect();
        self.selected_ids.retain(|id| visible.contains(id));
        if self
            .selection_anchor
            .is_some_and(|id| !visible.contains(&id))
        {
            self.selection_anchor = None;
        }
    }

    /// Ids of the items shown in the current gallery view, in display order.
    pub fn visible_item_ids(&self) -> Vec<u64> {
        let mixed = match self.tab {
            Tab::Gallery => Some(&self.gallery_items),
            Tab::Favorites => Some(&self.favorite_items),
            Tab::Albums if self.open_album.is_some() => Some(&self.album_items),
            _ => None,
        };
        if let Some(items) = mixed {
            return items
                .iter()
                .map(|item| match *item {
                    FavoriteItem::Photo(index) => self.photos[index].id(),
                    FavoriteItem::Video(index) => self.videos[index].id(),
                })
                .collect();
        }
        match self.tab {
            Tab::Videos => self
                .filtered_videos
                .iter()
                .map(|&index| self.videos[index].id())
                .collect(),
            Tab::Map => Vec::new(),
            _ => self
                .filtered
                .iter()
                .map(|&index| self.photos[index].id())
                .collect(),
        }
    }

    pub fn clear_selection(&mut self) {
        self.selected_ids.clear();
        self.selection_anchor = None;
        self.selection_drag = None;
    }

    /// Photos and videos that are selected in the current view. A grouped
    /// cloud item resolves to its preferred local file.
    pub fn selected_photos(&self) -> Vec<Photo> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut selected = Vec::new();
        for photo in self.photos.iter().chain(self.videos.iter()) {
            if !self.selected_ids.contains(&photo.id()) {
                continue;
            }
            let resolved = if self.group_duplicates {
                let key = photo.key();
                self.duplicates
                    .group_for_key(&key)
                    .and_then(|group| group.local_keys.first())
                    .and_then(|local_key| {
                        self.photos
                            .iter()
                            .chain(self.videos.iter())
                            .find(|candidate| candidate.key() == *local_key)
                    })
                    .unwrap_or(photo)
            } else {
                photo
            };
            if seen.insert(resolved.key()) {
                selected.push(resolved.clone());
            }
        }
        selected
    }

    /// Toggle one item in the selection, for Alt+click or Ctrl+click.
    pub fn toggle_select(&mut self, id: u64) {
        if !self.selected_ids.insert(id) {
            self.selected_ids.remove(&id);
        }
        self.selection_anchor = Some(id);
    }

    /// Select the range from the anchor to `id`, for Shift+click.
    pub fn select_range(&mut self, id: u64) {
        let order = self.visible_item_ids();
        let Some(target) = order.iter().position(|&item| item == id) else {
            self.selected_ids.clear();
            self.selected_ids.insert(id);
            self.selection_anchor = Some(id);
            return;
        };
        let anchor = self
            .selection_anchor
            .and_then(|anchor| order.iter().position(|&item| item == anchor));
        let Some(anchor) = anchor else {
            self.selected_ids.clear();
            self.selected_ids.insert(id);
            self.selection_anchor = Some(id);
            return;
        };
        let (start, end) = if anchor <= target {
            (anchor, target)
        } else {
            (target, anchor)
        };
        self.selected_ids.clear();
        self.selected_ids.extend(order[start..=end].iter().copied());
        if self.selection_anchor.is_none() {
            self.selection_anchor = Some(order[anchor]);
        }
    }

    /// Keep the current selection when it already holds the right-clicked
    /// item; otherwise select only that item.
    pub fn select_for_context(&mut self, id: u64) {
        let id = if self.group_duplicates {
            if let Some(index) = self.photos.iter().position(|photo| photo.id() == id) {
                let canonical = self.canonical_photo_index(index);
                self.photos[canonical].id()
            } else if let Some(index) = self.videos.iter().position(|video| video.id() == id) {
                let canonical = self.canonical_video_index(index);
                self.videos[canonical].id()
            } else {
                id
            }
        } else {
            id
        };
        if !self.selected_ids.contains(&id) {
            self.selected_ids.clear();
            self.selected_ids.insert(id);
            self.selection_anchor = Some(id);
        }
    }

    pub fn selection_all_local(&self) -> bool {
        let items = self.selected_photos();
        !items.is_empty()
            && items
                .iter()
                .all(|photo| crate::cloud::provider_for(&photo.path).is_none())
    }

    pub fn selection_all_local_files(&self) -> bool {
        let items = self.selected_photos();
        !items.is_empty()
            && items.iter().all(|photo| {
                crate::cloud::provider_for(&photo.path).is_none() && photo.path.is_file()
            })
    }

    /// Open a photo from a tile or context menu.
    pub fn open_photo_index(&mut self, ctx: &Context, photo_index: usize) {
        let photo_index = self.canonical_photo_index(photo_index);
        if photo_index >= self.photos.len() {
            return;
        }
        if let Some(position) = self.filtered.iter().position(|&index| index == photo_index) {
            self.open_viewer(ctx, position);
        } else {
            self.open_viewer_list(ctx, vec![photo_index], 0);
        }
    }

    fn selected_local_file_paths(&self) -> Vec<PathBuf> {
        self.selected_photos()
            .into_iter()
            .filter(|photo| {
                crate::cloud::provider_for(&photo.path).is_none() && photo.path.is_file()
            })
            .map(|photo| photo.path)
            .collect()
    }

    /// Put the selected files on the Windows clipboard for Copy or Cut.
    pub fn context_copy_selected(&mut self, ctx: &Context, cut: bool) {
        let paths = self.selected_local_file_paths();
        if paths.is_empty() {
            self.show_import_notice(
                ctx,
                "The selected items are not files stored on this PC.".to_string(),
            );
            return;
        }
        match crate::file_ops::copy_paths_to_clipboard(&paths, cut) {
            Ok(()) => {
                let verb = if cut { "Cut" } else { "Copied" };
                self.show_import_notice(
                    ctx,
                    format!(
                        "{verb} {} {} to the clipboard.",
                        paths.len(),
                        if paths.len() == 1 { "item" } else { "items" }
                    ),
                );
            }
            Err(e) => self.show_import_notice(ctx, format!("Could not copy the files: {e}")),
        }
    }

    fn folder_is_indexed(&self, folder: &std::path::Path) -> bool {
        let key = util::path_key(folder);
        self.roots.iter().any(|root| {
            let root = util::path_key(root);
            key == root || key.starts_with(&format!("{root}\\"))
        })
    }

    /// Paste files from the Windows clipboard into the open album, or into the
    /// Pictures folder when no album is open.
    pub fn context_paste(&mut self, ctx: &Context) {
        let sources = match crate::file_ops::clipboard_file_paths() {
            Ok(paths) => paths,
            Err(e) => {
                self.show_import_notice(ctx, format!("Could not read the clipboard: {e}"));
                return;
            }
        };
        if sources.is_empty() {
            self.show_import_notice(ctx, "The clipboard does not contain files.".to_string());
            return;
        }
        let destination = if let Some((folder, _)) = &self.open_album {
            PathBuf::from(folder)
        } else if let Some(pictures) = import::pictures_dir() {
            pictures
        } else {
            self.show_import_notice(ctx, "Could not find your Pictures folder.".to_string());
            return;
        };
        if let Err(e) = std::fs::create_dir_all(&destination) {
            self.show_import_notice(ctx, format!("Could not create the folder: {e}"));
            return;
        }
        let cut = crate::file_ops::clipboard_is_cut();
        let mut pasted = Vec::new();
        let mut errors = Vec::new();
        let mut skipped = 0usize;
        let destination_key = util::path_key(&destination);
        for source in &sources {
            if !source.is_file() || crate::cloud::provider_for(source).is_some() {
                skipped += 1;
                continue;
            }
            if cut
                && source
                    .parent()
                    .is_some_and(|parent| util::path_key(parent) == destination_key)
            {
                skipped += 1;
                continue;
            }
            let result = if cut {
                crate::file_ops::move_file(source, &destination)
            } else {
                crate::file_ops::copy_file(source, &destination)
            };
            match result {
                Ok(path) => pasted.push(path),
                Err(e) => errors.push(format!(
                    "{}: {e}",
                    source
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                )),
            }
        }
        if !pasted.is_empty() && self.folder_is_indexed(&destination) {
            self.start_refresh_with_imports(ctx, pasted.clone());
        }
        let mut message = if !pasted.is_empty() {
            format!(
                "{} {} {} to {}.",
                if cut { "Moved" } else { "Pasted" },
                pasted.len(),
                if pasted.len() == 1 { "item" } else { "items" },
                destination.display()
            )
        } else if let Some(first) = errors.first() {
            format!("Paste failed: {first}")
        } else {
            "No files were pasted.".to_string()
        };
        if skipped > 0 {
            message.push_str(&format!(" Skipped {skipped}."));
        }
        if !errors.is_empty() {
            crate::logging::warn(format!("paste: {}", errors[0]));
        }
        self.show_import_notice(ctx, message);
    }

    /// Copy the selected original files into a folder chosen by the user.
    pub fn context_export_selected(&mut self, ctx: &Context) {
        let paths = self.selected_local_file_paths();
        if paths.is_empty() {
            self.show_import_notice(
                ctx,
                "The selected items are not files stored on this PC.".to_string(),
            );
            return;
        }
        let folder = match import::pick_export_folder() {
            Ok(Some(folder)) => folder,
            Ok(None) => return,
            Err(e) => {
                self.show_import_notice(ctx, format!("Could not choose the export folder: {e}"));
                return;
            }
        };
        if let Err(e) = std::fs::create_dir_all(&folder) {
            self.show_import_notice(ctx, format!("Could not create the export folder: {e}"));
            return;
        }
        let mut exported = Vec::new();
        let mut errors = Vec::new();
        for source in &paths {
            match crate::file_ops::copy_file(source, &folder) {
                Ok(path) => exported.push(path),
                Err(e) => errors.push(format!(
                    "{}: {e}",
                    source
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                )),
            }
        }
        if !exported.is_empty() && self.folder_is_indexed(&folder) {
            self.start_refresh_with_imports(ctx, exported.clone());
        }
        let message = if !exported.is_empty() {
            format!(
                "Exported {} {} to {}.",
                exported.len(),
                if exported.len() == 1 { "item" } else { "items" },
                folder.display()
            )
        } else if let Some(first) = errors.first() {
            format!("Export failed: {first}")
        } else {
            "No files were exported.".to_string()
        };
        if !errors.is_empty() {
            crate::logging::warn(format!("export: {}", errors[0]));
        }
        self.show_import_notice(ctx, message);
    }

    /// Open the delete confirmation dialog for the selected local files.
    pub fn request_delete_selected(&mut self, ctx: &Context) {
        let photos = self.selected_photos();
        if photos.is_empty() {
            return;
        }
        if photos
            .iter()
            .any(|photo| crate::cloud::provider_for(&photo.path).is_some())
        {
            self.show_import_notice(
                ctx,
                "Delete is available for files stored on this PC only.".to_string(),
            );
            return;
        }
        self.delete_confirm = Some(DeleteConfirmState {
            photos,
            delete_from_disk: false,
        });
    }

    /// Remove selected items from the gallery, and optionally move their files
    /// to the Recycle Bin. Returns after the confirmation dialog is accepted.
    pub fn confirm_delete_selected(&mut self, ctx: &Context, delete_from_disk: bool) {
        let Some(state) = self.delete_confirm.take() else {
            return;
        };
        let mut removed_keys: HashSet<String> = HashSet::new();
        let mut hidden_keys: Vec<String> = Vec::new();
        let mut disk_keys: Vec<String> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        for photo in &state.photos {
            let key = photo.key();
            if delete_from_disk {
                if let Err(e) = crate::file_ops::move_to_recycle_bin(&photo.path) {
                    errors.push(format!("{}: {e}", photo.file_name()));
                    continue;
                }
                disk_keys.push(key.clone());
            } else {
                hidden_keys.push(key.clone());
            }
            removed_keys.insert(key);
        }
        if !hidden_keys.is_empty() {
            for key in &hidden_keys {
                self.hidden.insert(key.clone());
            }
            if let Err(e) = self.store.hide_keys(&hidden_keys) {
                crate::logging::warn(format!("could not save hidden items: {e}"));
            }
        }
        if !disk_keys.is_empty()
            && let Err(e) = self.store.remove_entries(&disk_keys)
        {
            crate::logging::warn(format!("could not remove index entries: {e}"));
        }
        let removed = state
            .photos
            .iter()
            .filter(|photo| removed_keys.contains(&photo.key()))
            .collect::<Vec<_>>();
        let removed_ids: HashSet<u64> = removed.iter().map(|photo| photo.id()).collect();
        if !removed_ids.is_empty() {
            self.map.dismiss_bubble();
            self.photos
                .retain(|photo| !removed_keys.contains(&photo.key()));
            self.videos
                .retain(|photo| !removed_keys.contains(&photo.key()));
            self.thumb_textures
                .retain(|id, _| !removed_ids.contains(id));
            self.thumb_failed.retain(|id| !removed_ids.contains(id));
            self.thumb_cloud.retain(|id| !removed_ids.contains(id));
            self.thumb_cloud_failed
                .retain(|id| !removed_ids.contains(id));
            self.duplicates.retain_present(
                &self
                    .photos
                    .iter()
                    .chain(self.videos.iter())
                    .map(Photo::key)
                    .collect(),
            );
            self.selected_ids.retain(|id| !removed_ids.contains(id));
            if self
                .selection_anchor
                .is_some_and(|id| removed_ids.contains(&id))
            {
                self.selection_anchor = None;
            }
            self.layout = None;
            self.albums_dirty = true;
            self.recompute_filter();
            self.prune_thumbnails_now();
        }
        let count = removed.len();
        let message = if errors.is_empty() {
            if delete_from_disk {
                format!(
                    "Moved {count} {} to the Recycle Bin.",
                    if count == 1 { "file" } else { "files" }
                )
            } else {
                format!(
                    "Removed {count} {} from the gallery.",
                    if count == 1 { "item" } else { "items" }
                )
            }
        } else {
            crate::logging::warn(format!("delete: {}", errors[0]));
            format!(
                "Removed {count} {}; {} could not be deleted: {}",
                if count == 1 { "item" } else { "items" },
                errors.len(),
                errors[0]
            )
        };
        self.show_import_notice(ctx, message);
        ctx.request_repaint();
    }

    fn prune_thumbnails_now(&self) {
        let live: HashMap<String, (i64, u64)> = self
            .photos
            .iter()
            .chain(self.videos.iter())
            .map(|item| (item.key(), (item.date_modified, item.size)))
            .collect();
        self.thumbs.prune_cache(live);
    }

    pub fn set_tab(&mut self, tab: Tab) {
        if self.tab == tab && self.open_album.is_none() {
            return;
        }
        if tab != Tab::Map {
            self.map.dismiss_bubble();
        }
        self.clear_selection();
        self.tab = tab;
        self.open_album = None;
        self.filter_open = false;
        self.view_open = false;
        self.create_open = false;
        self.recompute_filter();
        self.scroll_generation += 1;
        self.scroll_to_top = true;
        self.timeline.reset(self.scroll_generation);
    }

    pub fn open_album(&mut self, key: String, name: String) {
        self.clear_selection();
        self.tab = Tab::Albums;
        self.open_album = Some((key, name));
        self.filter_open = false;
        self.view_open = false;
        self.create_open = false;
        self.recompute_filter();
        self.scroll_generation += 1;
        self.scroll_to_top = true;
        self.timeline.reset(self.scroll_generation);
    }

    pub fn close_album(&mut self) {
        self.clear_selection();
        self.open_album = None;
        self.filter_open = false;
        self.view_open = false;
        self.create_open = false;
        self.recompute_filter();
        self.scroll_generation += 1;
        self.scroll_to_top = true;
        self.timeline.reset(self.scroll_generation);
    }

    fn raw_rating_of_key(&self, key: &str) -> Rating {
        if let Some(&rating) = self.ratings.get(key) {
            return rating;
        }
        // iCloud Photos keeps favorites in its own database, not in the file.
        if self.icloud_favorites.contains(key) && !self.cleared_favorites.contains(key) {
            return Rating::Favorite;
        }
        Rating::Unrated
    }

    pub fn rating_of(&self, photo: &Photo) -> Rating {
        let key = photo.key();
        if self.group_duplicates
            && let Some(group) = self.duplicates.group_for_key(&key)
        {
            let mut fallback = Rating::Unrated;
            for member in group.all_keys() {
                let rating = self.raw_rating_of_key(member);
                if rating == Rating::Favorite {
                    return Rating::Favorite;
                }
                if rating != Rating::Unrated && fallback == Rating::Unrated {
                    fallback = rating;
                }
            }
            return fallback;
        }
        self.raw_rating_of_key(&key)
    }

    /// Mark the photo shown in the viewer as a favorite, or remove the rating.
    pub fn toggle_favorite_current(&mut self) {
        let Some(photo_index) = self
            .viewer
            .as_ref()
            .and_then(|v| self.viewer_photo_index(v))
        else {
            return;
        };
        let current = self.rating_of(&self.photos[photo_index]);
        let next = if current == Rating::Favorite {
            Rating::Unrated
        } else {
            Rating::Favorite
        };
        self.set_rating_current(next);
    }

    /// Mark the photo shown in the viewer as disliked, or remove the rating.
    pub fn toggle_dislike_current(&mut self) {
        let Some(photo_index) = self
            .viewer
            .as_ref()
            .and_then(|v| self.viewer_photo_index(v))
        else {
            return;
        };
        let current = self.rating_of(&self.photos[photo_index]);
        let next = if current == Rating::Disliked {
            Rating::Unrated
        } else {
            Rating::Disliked
        };
        self.set_rating_current(next);
    }

    /// Save a rating for the photo shown in the viewer. Local JPEG/TIFF photos
    /// keep it in EXIF; cloud photos and other formats keep it in the local
    /// database.
    fn set_rating_current(&mut self, rating: Rating) {
        let Some(photo_index) = self
            .viewer
            .as_ref()
            .and_then(|v| self.viewer_photo_index(v))
        else {
            return;
        };
        let photo = self.photos[photo_index].clone();
        let key = photo.key();
        let is_local = crate::cloud::provider_for(&photo.path).is_none();
        let exif_path =
            (is_local && crate::rating::supports_exif(&photo.path)).then_some(photo.path.as_path());
        self.store_rating(&key, rating, exif_path);
    }

    /// Mark a video as a favorite, or remove the rating. Videos have no EXIF
    /// rating tag, so the rating is kept in the local database.
    pub fn toggle_video_favorite(&mut self, video_index: usize) {
        let Some(video) = self.videos.get(video_index) else {
            return;
        };
        let current = self.rating_of(video);
        let next = if current == Rating::Favorite {
            Rating::Unrated
        } else {
            Rating::Favorite
        };
        let key = video.key();
        self.store_rating(&key, next, None);
        if self.tab == Tab::Favorites || self.favorites_only {
            self.recompute_filter();
        }
    }

    fn store_rating(&mut self, key: &str, rating: Rating, exif_path: Option<&std::path::Path>) {
        let keys: Vec<String> = if self.group_duplicates {
            self.duplicates
                .group_for_key(key)
                .map(|group| group.all_keys().cloned().collect())
                .unwrap_or_else(|| vec![key.to_string()])
        } else {
            vec![key.to_string()]
        };
        for member in keys {
            let member_exif_path = (member == key).then_some(exif_path).flatten();
            self.store_rating_key(&member, rating, member_exif_path);
        }
    }

    fn store_rating_key(&mut self, key: &str, rating: Rating, exif_path: Option<&std::path::Path>) {
        if let Some(path) = exif_path
            && let Err(e) = crate::rating::write_rating(path, rating)
        {
            crate::logging::warn(format!(
                "could not write the rating to {}: {e}",
                path.display()
            ));
        }
        if rating == Rating::Unrated {
            self.ratings.remove(key);
        } else {
            self.ratings.insert(key.to_string(), rating);
        }
        self.store.set_rating(key, rating);
        // Removing a favorite that comes from iCloud is a local change only;
        // remember it so the iCloud flag does not bring it back on refresh.
        if self.icloud_favorites.contains(key) {
            let cleared = rating == Rating::Unrated;
            if cleared {
                self.cleared_favorites.insert(key.to_string());
            } else {
                self.cleared_favorites.remove(key);
            }
            self.store.set_cleared(key, cleared);
        }
    }

    pub fn prepare_layout(&mut self, width: f32, now_ms: i64) {
        let key = (width.to_bits(), self.filter_generation);
        if self.layout.is_none() || self.layout_key != key {
            let mixed = if self.tab == Tab::Gallery {
                Some(&self.gallery_items)
            } else if self.tab == Tab::Favorites {
                Some(&self.favorite_items)
            } else if self.tab == Tab::Albums && self.open_album.is_some() {
                Some(&self.album_items)
            } else {
                None
            };
            let target = self.tile_size;
            let mode = self.view_mode;
            self.layout = Some(if let Some(items) = mixed {
                let mut times: Vec<i64> = Vec::with_capacity(items.len());
                let mut aspects: Vec<f32> = Vec::with_capacity(items.len());
                for item in items {
                    match *item {
                        FavoriteItem::Photo(index) => {
                            let photo = &self.photos[index];
                            times.push(photo.timeline_time());
                            aspects.push(photo_aspect(photo.width, photo.height));
                        }
                        FavoriteItem::Video(index) => {
                            let video = &self.videos[index];
                            times.push(video.timeline_time());
                            aspects.push(photo_aspect(video.width, video.height));
                        }
                    }
                }
                ui::gallery::GridLayout::compute_times(
                    &times, &aspects, width, now_ms, target, mode,
                )
            } else {
                ui::gallery::GridLayout::compute(
                    &self.photos,
                    &self.filtered,
                    width,
                    now_ms,
                    target,
                    mode,
                )
            });
            self.layout_key = key;
        }
    }

    /// Open a photo in the viewer with an explicit list of photos to step
    /// through (used by map bubbles).
    pub fn open_photo_in_viewer_list(
        &mut self,
        ctx: &Context,
        photo_index: usize,
        playlist: Vec<usize>,
    ) {
        if let Some(pos) = playlist.iter().position(|&index| index == photo_index) {
            self.open_viewer_list(ctx, playlist, pos);
        }
    }

    /// Open a video in Bunnery with an explicit playlist (used by map bubbles).
    pub fn open_video_in_viewer_list(&mut self, ctx: &Context, playlist: Vec<Photo>, pos: usize) {
        self.open_video_at(ctx, playlist, pos);
    }

    fn poll_icloud_favorites(&mut self, ctx: &Context) {
        let Some(rx) = &self.icloud_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(favorites) => {
                self.icloud_rx = None;
                self.apply_icloud_favorites(favorites);
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.icloud_rx = None;
            }
        }
    }

    fn apply_icloud_favorites(&mut self, favorites: HashSet<String>) {
        self.icloud_favorites = favorites;
        let before = self.cleared_favorites.len();
        self.cleared_favorites
            .retain(|key| self.icloud_favorites.contains(key));
        if self.cleared_favorites.len() != before
            && let Err(e) = self.store.replace_cleared(&self.cleared_favorites)
        {
            crate::logging::warn(format!("could not save cleared favorites: {e}"));
        }
        if (self.tab == Tab::Favorites || self.favorites_only) && self.viewer.is_none() {
            self.recompute_filter();
        }
    }

    fn drain_index_events(&mut self) {
        type FinishedIndex = (
            Vec<Photo>,
            Vec<Photo>,
            IndexSource,
            HashSet<String>,
            HashMap<String, GeoPoint>,
            u64,
            bool,
            crate::duplicates::DuplicateIndex,
        );
        let mut finished: Option<FinishedIndex> = None;
        if let Some(rx) = &self.index_rx {
            loop {
                match rx.try_recv() {
                    Ok(IndexEvent::Progress { found }) => {
                        self.progress_found = found;
                    }
                    Ok(IndexEvent::Finished {
                        photos,
                        videos,
                        source,
                        icloud_favorites,
                        locations,
                        locations_generation,
                        data_changed,
                        duplicates,
                    }) => {
                        finished = Some((
                            photos,
                            videos,
                            source,
                            icloud_favorites,
                            locations,
                            locations_generation,
                            data_changed,
                            duplicates,
                        ));
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        if self.indexing && finished.is_none() {
                            // The indexer thread ended without a result; look again on refresh.
                            crate::logging::warn("indexer thread ended unexpectedly");
                            self.indexing = false;
                            self.index_rx = None;
                            self.index_error = Some(
                                "The photo index stopped unexpectedly. Press Refresh to try again."
                                    .to_string(),
                            );
                        }
                        break;
                    }
                }
            }
        }

        if let Some((
            mut photos,
            mut videos,
            source,
            icloud_favorites,
            locations,
            locations_generation,
            data_changed,
            duplicates,
        )) = finished
        {
            self.indexing = false;
            self.index_rx = None;
            self.index_error = None;
            self.update_offline_libraries();
            if !self.hidden.is_empty() {
                photos.retain(|photo| !self.hidden.contains(&photo.key()));
                videos.retain(|video| !self.hidden.contains(&video.key()));
            }
            let previous_viewer = self.viewer.as_ref().map(|viewer| {
                let playlist_ids: Vec<u64> = viewer
                    .playlist
                    .iter()
                    .filter_map(|&index| self.photos.get(index).map(|photo| photo.id()))
                    .collect();
                (playlist_ids, viewer.current_id)
            });
            self.photos = photos;
            if let Some(photo) = &self.external_open
                && !self.photos.iter().any(|p| p.key() == photo.key())
            {
                self.photos.push(photo.clone());
            }
            self.videos = videos;
            if let Some(video) = &self.external_video
                && !self.videos.iter().any(|item| item.key() == video.key())
            {
                self.videos.push(video.clone());
            }
            self.duplicates = duplicates;
            self.duplicates.retain_present(
                &self
                    .photos
                    .iter()
                    .chain(self.videos.iter())
                    .map(Photo::key)
                    .collect(),
            );
            self.source = Some(source);
            // Retry thumbnails that failed, for example while a drive was away.
            self.thumb_failed.clear();
            if locations_generation == self.location_store.generation() {
                // Keep points from a scan that finished while this refresh was
                // running, as long as those files are still in the index.
                let mut merged = locations;
                for item in self.photos.iter().chain(self.videos.iter()) {
                    let key = item.key();
                    if !merged.contains_key(&key)
                        && let Some(&point) = self.locations.get(&key)
                    {
                        merged.insert(key, point);
                    }
                }
                self.locations = merged;
            } else {
                crate::logging::warn(
                    "ignored location results from an index refresh that finished before a location reset",
                );
            }
            self.rebuild_search_text();
            // The refresh read EXIF ratings for local photos and saved them,
            // and read the current favorites from iCloud's database.
            self.ratings = self.store.load_ratings();
            self.icloud_favorites = icloud_favorites;
            self.cleared_favorites
                .retain(|key| self.icloud_favorites.contains(key));
            if let Err(e) = self.store.replace_cleared(&self.cleared_favorites) {
                crate::logging::warn(format!("could not save cleared favorites: {e}"));
            }
            self.recompute_filter();
            if let Some((playlist_ids, previous_id)) = previous_viewer {
                let index_by_id: HashMap<u64, usize> = self
                    .photos
                    .iter()
                    .enumerate()
                    .map(|(index, photo)| (photo.id(), index))
                    .collect();
                let mut new_playlist: Vec<usize> = playlist_ids
                    .iter()
                    .filter_map(|id| index_by_id.get(id).copied())
                    .collect();
                if self.group_duplicates {
                    let mut seen = HashSet::new();
                    new_playlist = new_playlist
                        .into_iter()
                        .map(|index| self.canonical_photo_index(index))
                        .filter(|&index| seen.insert(index))
                        .collect();
                }
                let previous_index = index_by_id
                    .get(&previous_id)
                    .copied()
                    .map(|index| self.canonical_photo_index(index));
                let new_pos = previous_index
                    .and_then(|target| new_playlist.iter().position(|&index| index == target));
                match new_pos {
                    Some(pos) => {
                        if let Some(viewer) = self.viewer.as_mut() {
                            viewer.playlist = new_playlist;
                            viewer.pos = pos;
                        }
                    }
                    None => self.viewer = None,
                }
            }
            if data_changed || self.thumbs.cleanup_pending() {
                self.prune_thumbnails_now();
            }
            crate::logging::info(format!(
                "index ready: {} photos from {}",
                self.photos.len(),
                self.source.map(|s| s.label()).unwrap_or("?")
            ));
        }
    }

    fn poll_results(&mut self, ctx: &Context) {
        for result in self.thumbs.take_results() {
            match result {
                ThumbResult::Ready { id, bucket, image } => {
                    let bytes = image.width() * image.height() * 4;
                    let texture = ctx.load_texture(
                        format!("thumb-{id:016x}-{bucket}"),
                        image,
                        TextureOptions::LINEAR,
                    );
                    self.thumb_textures.insert(
                        id,
                        TextureEntry {
                            texture,
                            last_used: self.frame,
                            bucket,
                            bytes,
                        },
                    );
                }
                ThumbResult::CloudOnly { id, .. } => {
                    self.thumb_cloud.insert(id);
                }
                ThumbResult::CloudFailed { id, .. } => {
                    self.thumb_cloud.insert(id);
                    self.thumb_cloud_failed.insert(id);
                }
                ThumbResult::Failed { id, .. } => {
                    self.thumb_failed.insert(id);
                    // A failed decode after a cloud download is final too.
                    // Do not keep retrying it as a cloud placeholder.
                    self.thumb_cloud.remove(&id);
                }
            }
        }

        for result in self.viewer_loader.take_results() {
            match result {
                ViewerResult::Ready { id, image } => {
                    let active_path = self
                        .viewer_photo_index_for_id(id)
                        .and_then(|photo_index| self.photos.get(photo_index))
                        .map(|photo| photo.path.clone());
                    let is_raw = active_path.as_deref().is_some_and(util::is_raw_path);
                    let raw_adj = self.viewer.as_ref().and_then(|viewer| viewer.raw.clone());
                    let is_editable = active_path.as_deref().is_some_and(|path| {
                        util::is_editable_image_path(path) && !crate::cloud::is_online_only(path)
                    });
                    if is_raw {
                        self.raw_base = Some((id, image.clone()));
                    } else if self
                        .raw_base
                        .as_ref()
                        .is_some_and(|(base_id, _)| *base_id == id)
                    {
                        self.raw_base = None;
                    }
                    let (editor_open, edit_reload) = self
                        .viewer
                        .as_ref()
                        .map(|viewer| {
                            let current = viewer.current_id == id;
                            (
                                current
                                    && is_editable
                                    && viewer.left_panel_open
                                    && viewer.edit.is_none(),
                                current && viewer.edit_loading,
                            )
                        })
                        .unwrap_or((false, false));
                    if editor_open {
                        let needs_base = self
                            .edit_base
                            .as_ref()
                            .is_none_or(|(base_id, _)| *base_id != id);
                        if needs_base {
                            self.edit_base = Some((id, image.clone()));
                        }
                    } else if self
                        .edit_base
                        .as_ref()
                        .is_some_and(|(base_id, _)| *base_id == id)
                    {
                        self.edit_base = None;
                    }
                    let show_original = self
                        .viewer
                        .as_ref()
                        .is_some_and(|viewer| viewer.raw_show_original);
                    let image = match raw_adj.as_ref() {
                        Some(adj) if is_raw && !show_original && !adj.is_default() => {
                            crate::raw_develop::apply(&image, adj)
                        }
                        _ => image,
                    };
                    if !(edit_reload && self.viewer_textures.contains_key(&id)) {
                        let texture = ctx.load_texture(
                            format!("view-{id:016x}"),
                            image,
                            TextureOptions::LINEAR,
                        );
                        self.viewer_textures.insert(id, texture);
                        self.touch_viewer_texture(id);
                    }
                    if let Some(viewer) = self.viewer.as_mut()
                        && viewer.current_id == id
                    {
                        viewer.loading = false;
                        viewer.downloading = None;
                        viewer.error = None;
                        viewer.edit_loading = false;
                        viewer.edit_failed = false;
                        if is_raw && viewer.raw.is_none() {
                            viewer.raw = Some(crate::raw_develop::RawAdjustments::default());
                        }
                        if viewer.exif.is_none()
                            && let Some(path) = active_path.as_deref()
                        {
                            viewer.exif = Some(crate::exif_info::read(path));
                        }
                    }
                    // The file is local now: let a cloud placeholder become a
                    // real thumbnail the next time its tile is drawn.
                    if self.thumb_cloud.remove(&id)
                        | self.thumb_cloud_failed.remove(&id)
                        | self.thumb_failed.remove(&id)
                    {
                        ctx.request_repaint();
                    }
                }
                ViewerResult::Failed { id, message } => {
                    let failed_path = self
                        .viewer_photo_index_for_id(id)
                        .and_then(|photo_index| self.photos.get(photo_index))
                        .map(|photo| photo.path.clone());
                    let message = failed_path
                        .as_deref()
                        .and_then(|path| self.unavailable_message(path))
                        .unwrap_or(message);
                    if let Some(viewer) = self.viewer.as_mut()
                        && viewer.current_id == id
                    {
                        if viewer.edit_loading {
                            viewer.edit_loading = false;
                            viewer.edit_failed = true;
                            viewer.edit_status = Some(message.clone());
                        }
                        viewer.loading = false;
                        viewer.downloading = None;
                        viewer.error = Some(message);
                    }
                }
            }
        }
    }

    fn touch_viewer_texture(&mut self, id: u64) {
        self.viewer_lru.retain(|&x| x != id);
        self.viewer_lru.push(id);
        let current = self.viewer.as_ref().map(|v| v.current_id);
        let evict_oldest = |lru: &mut Vec<u64>, textures: &mut HashMap<u64, TextureHandle>| {
            if let Some(pos) = lru.iter().position(|&x| Some(x) != current) {
                let oldest = lru.remove(pos);
                textures.remove(&oldest);
            }
        };
        while self.viewer_lru.len() > MAX_VIEWER_TEXTURES {
            let before = self.viewer_lru.len();
            evict_oldest(&mut self.viewer_lru, &mut self.viewer_textures);
            if self.viewer_lru.len() == before {
                break;
            }
        }
        loop {
            let total: usize = self
                .viewer_textures
                .values()
                .map(|texture| texture.byte_size())
                .sum();
            if total <= MAX_VIEWER_TEXTURE_BYTES || self.viewer_lru.len() <= 1 {
                break;
            }
            let before = self.viewer_lru.len();
            evict_oldest(&mut self.viewer_lru, &mut self.viewer_textures);
            if self.viewer_lru.len() == before {
                break;
            }
        }
    }

    fn evict_thumb_textures(&mut self) {
        let total_bytes = |map: &HashMap<u64, TextureEntry>| -> usize {
            map.values().map(|entry| entry.bytes).sum()
        };
        if self.thumb_textures.len() <= MAX_THUMB_TEXTURES
            && total_bytes(&self.thumb_textures) <= MAX_THUMB_TEXTURE_BYTES
        {
            return;
        }
        let cutoff = self.frame.saturating_sub(120);
        self.thumb_textures
            .retain(|_, entry| entry.last_used >= cutoff);
        let mut bytes = total_bytes(&self.thumb_textures);
        if self.thumb_textures.len() <= MAX_THUMB_TEXTURES && bytes <= MAX_THUMB_TEXTURE_BYTES {
            return;
        }
        let mut by_age: Vec<(u64, u64, usize)> = self
            .thumb_textures
            .iter()
            .map(|(id, entry)| (*id, entry.last_used, entry.bytes))
            .collect();
        by_age.sort_by_key(|(_, used, _)| *used);
        for (id, _, entry_bytes) in by_age {
            if self.thumb_textures.len() <= MAX_THUMB_TEXTURES && bytes <= MAX_THUMB_TEXTURE_BYTES {
                break;
            }
            if self.thumb_textures.remove(&id).is_some() {
                bytes = bytes.saturating_sub(entry_bytes);
            }
        }
    }

    /// Photo index under the viewer position for the current viewer list.
    fn viewer_photo_index(&self, viewer: &ViewerState) -> Option<usize> {
        viewer
            .playlist
            .get(viewer.pos)
            .copied()
            .filter(|&index| index < self.photos.len())
    }

    fn viewer_photo_index_for_id(&self, id: u64) -> Option<usize> {
        self.viewer
            .as_ref()
            .filter(|viewer| viewer.current_id == id)
            .and_then(|viewer| self.viewer_photo_index(viewer))
    }

    pub fn open_viewer(&mut self, ctx: &Context, filtered_pos: usize) {
        let playlist = self.filtered.clone();
        self.open_viewer_list(ctx, playlist, filtered_pos);
    }

    pub fn open_viewer_list(&mut self, ctx: &Context, playlist: Vec<usize>, pos: usize) {
        let Some(&clicked_index) = playlist.get(pos) else {
            return;
        };
        let target_index = self.canonical_photo_index(clicked_index);
        let (playlist, pos) = if self.group_duplicates {
            let mut seen = HashSet::new();
            let canonical_playlist: Vec<usize> = playlist
                .into_iter()
                .map(|index| self.canonical_photo_index(index))
                .filter(|index| seen.insert(*index))
                .collect();
            let canonical_pos = canonical_playlist
                .iter()
                .position(|&index| index == target_index)
                .unwrap_or(0);
            (canonical_playlist, canonical_pos)
        } else {
            (playlist, pos)
        };
        let Some(&photo_index) = playlist.get(pos) else {
            return;
        };
        if photo_index >= self.photos.len() {
            return;
        }
        self.filter_open = false;
        self.view_open = false;
        self.create_open = false;
        let photo = self.photos[photo_index].clone();
        // Read the EXIF rating again when a local photo opens, in case another
        // app changed it since the last refresh.
        if crate::cloud::provider_for(&photo.path).is_none()
            && crate::rating::supports_exif(&photo.path)
        {
            let rating = crate::rating::read_rating(&photo.path);
            let key = photo.key();
            if rating == Rating::Unrated {
                self.ratings.remove(&key);
            } else {
                self.ratings.insert(key.clone(), rating);
            }
            self.store.set_rating(&key, rating);
        }
        let id = photo.id();
        self.viewer = Some(ViewerState {
            pos,
            playlist,
            current_id: id,
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
            loading: false,
            downloading: None,
            error: None,
            exif: None,
            raw: None,
            raw_status: None,
            raw_show_original: false,
            left_panel_open: util::is_raw_path(&photo.path),
            right_panel_open: true,
            edit: None,
            edit_status: None,
            edit_loading: false,
            edit_failed: false,
            edit_strokes: Vec::new(),
            edit_tool: crate::image_edit::EditTool::Pen,
            edit_color: [255, 64, 64],
            swipe_active: false,
            swipe_dx: 0.0,
            wheel_acc: 0.0,
            wheel_scroll_last: 0.0,
            wheel_lock: false,
            slide_dir: 0.0,
            slide_started: 0.0,
        });
        self.edit_base = None;
        self.ensure_viewer_image(ctx);
    }

    /// Drop a cached texture that contains drawing edits. Without this, the
    /// edited image can reappear after the edits themselves are discarded.
    fn discard_edited_texture(&mut self) {
        let Some(viewer) = self.viewer.as_ref() else {
            return;
        };
        let edited = viewer.edit.as_ref().is_some_and(|edit| edit.has_edits())
            || !viewer.edit_strokes.is_empty();
        if !edited {
            return;
        }
        let id = viewer.current_id;
        self.viewer_textures.remove(&id);
        self.viewer_lru.retain(|&x| x != id);
    }

    pub fn close_viewer(&mut self) {
        self.discard_edited_texture();
        self.viewer = None;
        self.raw_base = None;
        self.edit_base = None;
        // Favorites may have changed while the viewer was open.
        if self.tab == Tab::Favorites || self.favorites_only {
            self.recompute_filter();
        }
    }

    fn ensure_viewer_image(&mut self, ctx: &Context) {
        let photo_index = self
            .viewer
            .as_ref()
            .and_then(|viewer| self.viewer_photo_index(viewer));
        let unavailable = photo_index
            .and_then(|photo_index| self.photos.get(photo_index))
            .and_then(|photo| self.unavailable_message(&photo.path));
        let Some(viewer) = self.viewer.as_mut() else {
            return;
        };
        let Some(photo_index) = photo_index else {
            return;
        };
        let photo = &self.photos[photo_index];
        let id = photo.id();
        let same = viewer.current_id == id;
        viewer.current_id = id;
        if viewer.exif.is_none() && !crate::cloud::is_online_only(&photo.path) {
            viewer.exif = Some(crate::exif_info::read(&photo.path));
        }
        let is_raw = util::is_raw_path(&photo.path);
        if is_raw {
            if viewer.raw.is_none() {
                viewer.raw = Some(crate::raw_develop::RawAdjustments::default());
            }
        } else {
            viewer.raw = None;
        }

        if self.viewer_textures.contains_key(&id) {
            let need_raw_base = is_raw
                && self
                    .raw_base
                    .as_ref()
                    .is_none_or(|(base_id, _)| *base_id != id);
            if !need_raw_base {
                viewer.loading = false;
                viewer.error = None;
                self.touch_viewer_texture(id);
                return;
            }
        }
        if same && viewer.loading {
            return;
        }
        if let Some(message) = unavailable {
            viewer.loading = false;
            viewer.downloading = None;
            viewer.error = Some(message);
            ctx.request_repaint();
            return;
        }
        viewer.loading = true;
        viewer.error = None;
        // Lazy cloud loading: an online-only photo is downloaded when opened.
        viewer.downloading = if crate::cloud::is_online_only(&photo.path) {
            Some(
                crate::cloud::provider_for(&photo.path)
                    .unwrap_or(crate::cloud::CloudProvider::Other),
            )
        } else {
            None
        };
        self.viewer_loader.request(id, photo.path.clone());
        ctx.request_repaint();
    }

    pub fn step_viewer(&mut self, ctx: &Context, delta: i32) {
        let (target, old_id, old_edited) = {
            let Some(viewer) = self.viewer.as_ref() else {
                return;
            };
            let target = viewer.pos as i64 + delta as i64;
            if target < 0 || target as usize >= viewer.playlist.len() {
                return;
            }
            let edited = viewer.edit.as_ref().is_some_and(|edit| edit.has_edits())
                || !viewer.edit_strokes.is_empty();
            (target as usize, viewer.current_id, edited)
        };
        if old_edited {
            self.viewer_textures.remove(&old_id);
            self.viewer_lru.retain(|&x| x != old_id);
        }
        let Some(viewer) = self.viewer.as_mut() else {
            return;
        };
        viewer.pos = target;
        viewer.zoom = 1.0;
        viewer.pan = egui::Vec2::ZERO;
        viewer.current_id = 0;
        viewer.loading = true;
        viewer.downloading = None;
        viewer.error = None;
        viewer.exif = None;
        viewer.raw = None;
        viewer.raw_status = None;
        viewer.raw_show_original = false;
        viewer.edit = None;
        viewer.edit_status = None;
        viewer.edit_loading = false;
        viewer.edit_failed = false;
        viewer.edit_strokes.clear();
        viewer.edit_tool = crate::image_edit::EditTool::Pen;
        viewer.edit_color = [255, 64, 64];
        viewer.swipe_active = false;
        viewer.swipe_dx = 0.0;
        viewer.wheel_acc = 0.0;
        viewer.wheel_lock = false;
        viewer.slide_dir = delta.signum() as f32;
        viewer.slide_started = ctx.input(|i| i.time);
        self.edit_base = None;
        self.raw_base = None;
        self.ensure_viewer_image(ctx);
    }

    /// Rebuild the viewer texture after a RAW develop slider changes or the
    /// before/after toggle changes.
    pub fn update_raw_preview(&mut self, ctx: &Context) {
        let Some((id, base)) = self.raw_base.as_ref() else {
            return;
        };
        let id = *id;
        let show_original = self
            .viewer
            .as_ref()
            .is_some_and(|viewer| viewer.raw_show_original);
        let adj = self
            .viewer
            .as_ref()
            .and_then(|viewer| viewer.raw.clone())
            .unwrap_or_default();
        let image = if show_original || adj.is_default() {
            base.clone()
        } else {
            crate::raw_develop::apply(base, &adj)
        };
        let texture = ctx.load_texture(
            format!("view-raw-{id:016x}-{}", self.frame),
            image,
            TextureOptions::LINEAR,
        );
        self.viewer_textures.insert(id, texture);
        self.touch_viewer_texture(id);
    }

    /// Create the drawing edit state from the loaded base image, if needed.
    pub fn ensure_edit_state(&mut self, ctx: &Context) -> bool {
        let current_id = {
            let Some(viewer) = self.viewer.as_ref() else {
                return false;
            };
            if viewer.edit.is_some() {
                return true;
            }
            viewer.current_id
        };
        let Some((base_id, base)) = self.edit_base.take() else {
            return false;
        };
        if base_id != current_id {
            return false;
        }
        let (strokes, tool, color) = self
            .viewer
            .as_mut()
            .map(|viewer| {
                (
                    std::mem::take(&mut viewer.edit_strokes),
                    viewer.edit_tool,
                    viewer.edit_color,
                )
            })
            .unwrap_or((Vec::new(), crate::image_edit::EditTool::Pen, [255, 64, 64]));
        let restored = !strokes.is_empty();
        let mut state = crate::image_edit::EditState::new(base);
        state.tool = tool;
        state.set_color_rgb(color);
        if restored {
            state.restore_strokes(strokes);
            self.update_edit_texture(ctx, &state, None);
        }
        let Some(viewer) = self.viewer.as_mut() else {
            return false;
        };
        if viewer.current_id != current_id {
            return false;
        }
        viewer.edit = Some(state);
        true
    }

    /// Load the current photo again when the Edit panel needs a base image.
    pub fn request_edit_base(&mut self, ctx: &Context) {
        let Some(viewer) = self.viewer.as_ref() else {
            return;
        };
        let id = viewer.current_id;
        if viewer.edit.is_some() || viewer.edit_loading || viewer.edit_failed || viewer.loading {
            return;
        }
        if self
            .edit_base
            .as_ref()
            .is_some_and(|(base_id, _)| *base_id == id)
        {
            return;
        }
        let Some(&photo_index) = self.filtered.get(viewer.pos) else {
            return;
        };
        let Some(photo) = self.photos.get(photo_index) else {
            return;
        };
        if !util::is_editable_image_path(&photo.path) || crate::cloud::is_online_only(&photo.path) {
            return;
        }
        let path = photo.path.clone();
        if let Some(message) = self.unavailable_message(&path) {
            if let Some(viewer) = self.viewer.as_mut()
                && viewer.current_id == id
            {
                viewer.edit_failed = true;
                viewer.edit_status = Some(message);
            }
            return;
        }
        if let Some(viewer) = self.viewer.as_mut() {
            if viewer.current_id != id {
                return;
            }
            viewer.edit_loading = true;
        }
        self.viewer_loader.request(id, path);
        ctx.request_repaint();
    }

    /// Update the viewer texture after a drawing edit changes pixels.
    pub fn update_edit_texture(
        &mut self,
        ctx: &Context,
        edit: &crate::image_edit::EditState,
        dirty: Option<[usize; 4]>,
    ) {
        let Some(id) = self.viewer.as_ref().map(|viewer| viewer.current_id) else {
            return;
        };
        let [width, height] = edit.edited.resolution();
        if let Some([x0, y0, x1, y1]) = dirty {
            let x0 = x0.min(width);
            let y0 = y0.min(height);
            let x1 = x1.min(width);
            let y1 = y1.min(height);
            if x1 > x0 && y1 > y0 {
                let mut pixels = Vec::with_capacity((x1 - x0) * (y1 - y0));
                let source = edit.edited.pixels();
                for y in y0..y1 {
                    for x in x0..x1 {
                        pixels.push(source[y * width + x]);
                    }
                }
                let sub = ColorImage::new([x1 - x0, y1 - y0], pixels);
                if let Some(texture) = self.viewer_textures.get_mut(&id) {
                    texture.set_partial([x0, y0], sub, TextureOptions::LINEAR);
                    self.touch_viewer_texture(id);
                    return;
                }
            }
        }
        let texture = ctx.load_texture(
            format!("view-edit-{id:016x}-{}", self.frame),
            edit.edited.clone(),
            TextureOptions::LINEAR,
        );
        self.viewer_textures.insert(id, texture);
        self.touch_viewer_texture(id);
    }

    /// Save the edited image as a JPEG or PNG copy next to the original.
    pub fn export_edited_image(
        &self,
        photo: &Photo,
        format: crate::raw_develop::ExportFormat,
        edit: &crate::image_edit::EditState,
    ) -> Result<PathBuf, String> {
        crate::raw_develop::save_image_copy(&edit.edited, &photo.path, format)
    }

    /// Save the adjusted RAW preview as a JPEG or PNG copy next to the original.
    pub fn export_raw_preview(
        &mut self,
        photo: &Photo,
        format: crate::raw_develop::ExportFormat,
    ) -> Result<PathBuf, String> {
        let Some((base_id, base)) = self.raw_base.as_ref() else {
            return Err("the RAW preview is not ready yet".to_string());
        };
        if *base_id != photo.id() {
            return Err("the RAW preview is not ready yet".to_string());
        }
        let adj = self
            .viewer
            .as_ref()
            .and_then(|viewer| viewer.raw.clone())
            .unwrap_or_default();
        crate::raw_develop::save_copy(base, &adj, &photo.path, format)
    }

    pub fn zoom_viewer(&mut self, factor: f32) {
        if let Some(viewer) = self.viewer.as_mut() {
            let zoom = (viewer.zoom * factor).clamp(1.0, 8.0);
            viewer.zoom = zoom;
            if zoom <= 1.0001 {
                viewer.zoom = 1.0;
                viewer.pan = egui::Vec2::ZERO;
            }
        }
    }

    pub fn reset_viewer_zoom(&mut self) {
        if let Some(viewer) = self.viewer.as_mut() {
            viewer.zoom = 1.0;
            viewer.pan = egui::Vec2::ZERO;
        }
    }
}

fn photo_from_file(path: &PathBuf) -> Photo {
    let meta = std::fs::metadata(path).ok();
    let date_modified = meta
        .as_ref()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0);
    let size = meta.as_ref().map(|meta| meta.len()).unwrap_or(0);
    let (width, height) = image::image_dimensions(path).unwrap_or((0, 0));
    Photo {
        path: path.clone(),
        date_taken: 0,
        date_modified,
        size,
        width,
        height,
    }
}

/// Match a search word against a file name or its full date label. The text
/// is checked only while a search is active, not for every item at startup.
fn item_matches_query(item: &Photo, query: &str) -> bool {
    let name = item
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if name.to_lowercase().contains(query) {
        return true;
    }
    util::full_datetime_label(item.timeline_time())
        .to_lowercase()
        .contains(query)
}

fn photo_file_name(photo: &Photo) -> &str {
    photo
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
}

fn favorite_time(item: FavoriteItem, photos: &[Photo], videos: &[Photo]) -> i64 {
    match item {
        FavoriteItem::Photo(index) => photos[index].timeline_time(),
        FavoriteItem::Video(index) => videos[index].timeline_time(),
    }
}

fn favorite_file_name<'a>(item: FavoriteItem, photos: &'a [Photo], videos: &'a [Photo]) -> &'a str {
    match item {
        FavoriteItem::Photo(index) => photo_file_name(&photos[index]),
        FavoriteItem::Video(index) => photo_file_name(&videos[index]),
    }
}

fn photo_aspect(width: u32, height: u32) -> f32 {
    if width > 0 && height > 0 {
        (width as f32 / height as f32).clamp(0.35, 3.5)
    } else {
        1.0
    }
}

fn album_name(folder: &std::path::Path, roots: &[PathBuf]) -> String {
    for root in roots {
        if let Ok(rel) = folder.strip_prefix(root) {
            if rel.as_os_str().is_empty() {
                return folder
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Pictures".to_string());
            }
            return rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" / ");
        }
    }
    folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| folder.to_string_lossy().into_owned())
}

impl Drop for BunneryApp {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(cancel) = &self.location_scan_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// The Pictures folders plus the added library folders, without duplicates.
fn build_roots(libraries: &[Library]) -> Vec<PathBuf> {
    let mut roots = util::picture_roots();
    for library in libraries {
        if !roots
            .iter()
            .any(|root| util::path_key(root) == util::path_key(&library.path))
        {
            roots.push(library.path.clone());
        }
    }
    // A library inside another root would make the scan visit its files twice.
    let all_roots = roots.clone();
    roots.retain(|root| {
        let key = util::path_key(root);
        !all_roots.iter().any(|other| {
            let other_key = util::path_key(other);
            other_key != key && crate::library::key_is_under(&key, other)
        })
    });
    roots
}

impl eframe::App for BunneryApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        ui::theme::sync(&ctx);
        let focused = ctx.input(|i| i.focused);
        if focused && !self.window_focused {
            self.update_offline_libraries();
        }
        self.window_focused = focused;
        self.frame += 1;
        self.poll_icloud_favorites(&ctx);
        self.poll_locations(&ctx);
        self.poll_import(&ctx);
        self.poll_location_scan(&ctx);
        self.poll_screenshot(&ctx);
        self.drain_index_events();
        if self.refresh_after_index && !self.indexing {
            let paths = std::mem::take(&mut self.pending_import_paths);
            self.start_refresh_with_imports(&ctx, paths);
        }
        self.poll_results(&ctx);
        self.poll_video_viewer(&ctx);
        if self.needs_refilter {
            self.recompute_filter();
        }

        // Clipboard shortcuts arrive as key presses because clipboard
        // translation is off. Pass them to a focused text field as egui
        // clipboard events; otherwise they act on the selected gallery files.
        if ctx.text_edit_focused() && ctx.input(|i| i.modifiers.command) {
            let (copy, cut, paste) = ctx.input(|i| {
                (
                    i.key_pressed(egui::Key::C),
                    i.key_pressed(egui::Key::X),
                    i.key_pressed(egui::Key::V),
                )
            });
            if copy {
                ctx.input_mut(|i| i.events.push(egui::Event::Copy));
            } else if cut {
                ctx.input_mut(|i| i.events.push(egui::Event::Cut));
            } else if paste && let Some(text) = crate::file_ops::clipboard_text() {
                ctx.input_mut(|i| i.events.push(egui::Event::Paste(text)));
            }
        }

        if self.viewer.is_none() && self.video_viewer.is_none() {
            if ctx.input(|i| i.key_pressed(egui::Key::F5)) {
                self.start_refresh(&ctx);
            }
            if ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::F)) {
                self.focus_search = true;
            }
            if self.delete_confirm.is_none() && !ctx.text_edit_focused() {
                let command = ctx.input(|i| i.modifiers.command);
                if command && ctx.input(|i| i.key_pressed(egui::Key::C)) {
                    self.context_copy_selected(&ctx, false);
                } else if command && ctx.input(|i| i.key_pressed(egui::Key::X)) {
                    self.context_copy_selected(&ctx, true);
                } else if command && ctx.input(|i| i.key_pressed(egui::Key::V)) {
                    self.context_paste(&ctx);
                } else if !command
                    && !self.selected_ids.is_empty()
                    && ctx.input(|i| i.key_pressed(egui::Key::Delete))
                {
                    self.request_delete_selected(&ctx);
                }
            }
        }

        if self.video_viewer.is_some() {
            ui::video_viewer::show(self, ui);
        } else if self.viewer.is_some() {
            ui::viewer::show(self, ui);
        } else {
            ui::gallery::show(self, ui);
        }

        if self.settings_open || self.settings_progress > 0.001 {
            ui::settings::show(self, &ctx);
        }

        self.evict_thumb_textures();
        if self.frame == 1 {
            crate::logging::info(format!(
                "startup: first frame drawn in {} ms",
                crate::logging::startup_ms()
            ));
        }
        if self.startup_pending {
            self.startup_pending = false;
            self.start_startup_background(&ctx);
        }
        if self.indexing {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
    }
}

fn status_for(
    indexing: bool,
    progress_found: usize,
    index_error: Option<&str>,
    offline_libraries: &[String],
    source: Option<IndexSource>,
) -> AppStatus {
    if indexing {
        let tooltip = if progress_found > 0 {
            format!(
                "Scanning: refreshing the photo index… {} items found",
                util::format_count(progress_found)
            )
        } else {
            "Scanning: refreshing the photo index…".to_string()
        };
        return AppStatus {
            health: AppHealth::Scanning,
            tooltip,
        };
    }
    if let Some(error) = index_error {
        return AppStatus {
            health: AppHealth::Error,
            tooltip: format!("Error: {error}"),
        };
    }
    if !offline_libraries.is_empty() {
        let tooltip = if offline_libraries.len() == 1 {
            format!(
                "Warning: library folder is not connected: {}",
                offline_libraries[0]
            )
        } else {
            format!(
                "Warning: {} library folders are not connected.",
                offline_libraries.len()
            )
        };
        return AppStatus {
            health: AppHealth::Warning,
            tooltip,
        };
    }
    match source {
        Some(IndexSource::LocalScan) => AppStatus {
            health: AppHealth::Ok,
            tooltip: "Photos are listed from Bunnery's index".to_string(),
        },
        Some(IndexSource::WindowsSearch) => AppStatus {
            health: AppHealth::Ok,
            tooltip: "Photos are listed from the Windows Search index.".to_string(),
        },
        None => AppStatus {
            health: AppHealth::Warning,
            tooltip: "Warning: The photo index is not built yet.".to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reports_scanning_and_index_errors() {
        let offline = vec!["C:\\Missing".to_string()];
        let scanning = status_for(true, 1200, Some("stopped"), &offline, None);
        assert_eq!(scanning.health, AppHealth::Scanning);
        assert_eq!(
            scanning.tooltip,
            "Scanning: refreshing the photo index… 1,200 items found"
        );
        let error = status_for(false, 0, Some("stopped"), &offline, None);
        assert_eq!(error.health, AppHealth::Error);
        assert_eq!(error.tooltip, "Error: stopped");
    }

    #[test]
    fn status_reports_offline_libraries_and_unbuilt_index_as_warnings() {
        let one = vec!["C:\\Missing".to_string()];
        let warning = status_for(false, 0, None, &one, Some(IndexSource::LocalScan));
        assert_eq!(warning.health, AppHealth::Warning);
        assert_eq!(
            warning.tooltip,
            "Warning: library folder is not connected: C:\\Missing"
        );
        let two = vec!["C:\\A".to_string(), "C:\\B".to_string()];
        let warning = status_for(false, 0, None, &two, None);
        assert_eq!(warning.health, AppHealth::Warning);
        assert_eq!(
            warning.tooltip,
            "Warning: 2 library folders are not connected."
        );
        let unbuilt = status_for(false, 0, None, &[], None);
        assert_eq!(unbuilt.health, AppHealth::Warning);
        assert_eq!(
            unbuilt.tooltip,
            "Warning: The photo index is not built yet."
        );
    }

    #[test]
    fn status_reports_ok_for_built_index_sources() {
        let local = status_for(false, 0, None, &[], Some(IndexSource::LocalScan));
        assert_eq!(local.health, AppHealth::Ok);
        assert_eq!(local.tooltip, "Photos are listed from Bunnery's index");
        let search = status_for(false, 0, None, &[], Some(IndexSource::WindowsSearch));
        assert_eq!(search.health, AppHealth::Ok);
        assert_eq!(
            search.tooltip,
            "Photos are listed from the Windows Search index."
        );
    }
}

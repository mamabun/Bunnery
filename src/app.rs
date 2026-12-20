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
use crate::ui::slide::SlideState;
use crate::ui::swipe::SwipeState;
use crate::ui::theme::ThemeMode;
use crate::util;

mod filters;
mod importer;
mod libraries;
mod selection;
mod viewer;

use viewer::VideoPlaybackPrefs;
pub use viewer::{VideoClickFeedback, VideoViewerState, ViewerState};

pub const MAX_THUMB_TEXTURES: usize = 600;
/// Approximate memory budget for cached grid thumbnails and viewer images.
const MAX_THUMB_TEXTURE_BYTES: usize = 64 * 1024 * 1024;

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FavoriteItem {
    Photo(usize),
    Video(usize),
}

/// One item in a viewer playlist. The playlist can mix photos and videos.
pub type ViewerItem = FavoriteItem;

/// Cover image for an album: its newest photo, or a video when the album has no photos.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlbumCover {
    Photo(usize),
    Video(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SelectionDragStage {
    /// Pressed, but not yet moving or holding long enough.
    Pending,
    /// Selection rectangle is active.
    Rect,
    /// A touch hold opened the tile context menu.
    Menu,
    /// This press only dismisses an open popup.
    Dismiss,
}

#[derive(Clone, Copy)]
pub struct SelectionDrag {
    pub start: egui::Pos2,
    pub current: egui::Pos2,
    pub stage: SelectionDragStage,
    pub additive: bool,
    /// True when the drag started from a touch screen press.
    pub touch: bool,
    /// Time when the press started, in egui seconds.
    pub started_at: f64,
    /// Selected tile under the finger when a touch press started.
    pub context_tile: Option<u64>,
}

impl SelectionDrag {
    /// True when this press must not also click the tile below it.
    pub fn blocks_click(&self) -> bool {
        self.stage != SelectionDragStage::Pending
    }
}

#[derive(Clone, Copy)]
pub struct TouchTileMenu {
    pub tile_id: u64,
    pub pos: egui::Pos2,
    /// Popup id once the tile has drawn the menu.
    pub popup_id: Option<egui::Id>,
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
    /// Touch selection mode: after a long press, taps toggle items instead of opening them.
    pub touch_selection_mode: bool,
    /// Open context menu for a selected tile after a touch hold.
    pub touch_tile_menu: Option<TouchTileMenu>,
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
    video_prefs: VideoPlaybackPrefs,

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
            touch_selection_mode: false,
            touch_tile_menu: None,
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
            video_prefs: VideoPlaybackPrefs::default(),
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
                app.open_viewer_playlist(ctx, vec![ViewerItem::Video(index)], 0);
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
        if !self.filtered.contains(&index) {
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
            }
        }
        self.scroll_generation += 1;
        self.scroll_to_top = true;
        self.timeline.reset(self.scroll_generation);
        self.filter_open = false;
        self.view_open = false;
        self.create_open = false;
        self.open_photo_index(ctx, index);
        if let Some(viewer) = self.viewer.as_mut() {
            viewer.left_panel_open = true;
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

    fn drain_index_events(&mut self, ctx: &Context) {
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
            let previous_viewer = self
                .viewer
                .as_ref()
                .map(|viewer| self.viewer_nav_snapshot(&viewer.nav));
            let previous_video_viewer = self
                .video_viewer
                .as_ref()
                .map(|viewer| self.viewer_nav_snapshot(&viewer.nav));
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
            if let Some((keys, current)) = previous_viewer {
                match self.restore_viewer_state(&keys, current) {
                    Some((playlist, pos)) => {
                        if let Some(viewer) = self.viewer.as_mut() {
                            viewer.nav.replace(playlist, pos);
                        }
                    }
                    None => self.viewer = None,
                }
            }
            if let Some((keys, current)) = previous_video_viewer {
                match self.restore_viewer_state(&keys, current) {
                    Some((playlist, pos)) => {
                        if let Some(viewer) = self.video_viewer.as_mut() {
                            viewer.nav.replace(playlist, pos);
                        }
                    }
                    None => self.close_video_viewer(ctx),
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

    fn refresh_after_change(&mut self, ctx: &Context) {
        if self.indexing {
            self.refresh_after_index = true;
        } else {
            self.start_refresh(ctx);
        }
        ctx.request_repaint();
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
        let dropped_paths: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|file| file.path().to_path_buf())
                .collect()
        });
        if !dropped_paths.is_empty() {
            self.import_dropped_paths(&ctx, dropped_paths);
        }
        self.poll_icloud_favorites(&ctx);
        self.poll_locations(&ctx);
        self.poll_import(&ctx);
        self.poll_location_scan(&ctx);
        self.poll_screenshot(&ctx);
        self.drain_index_events(&ctx);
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
    use super::viewer::ViewerNavigation;
    use super::*;

    #[test]
    fn viewer_navigation_keeps_playlist_position_and_transition_state_together() {
        let mut nav =
            ViewerNavigation::new(vec![ViewerItem::Photo(0), ViewerItem::Video(1)], 0, 0.0);
        assert_eq!(nav.current(), Some(ViewerItem::Photo(0)));
        nav.go_to(1, 1.0);
        assert_eq!(nav.current(), Some(ViewerItem::Video(1)));
        let (offset, active) = nav.slide.update(1.0, 400.0, true);
        assert_eq!((offset, active), (400.0, true));
        nav.replace(vec![ViewerItem::Video(2), ViewerItem::Photo(3)], 1);
        assert_eq!(nav.current(), Some(ViewerItem::Photo(3)));
        nav.pos = 99;
        assert_eq!(nav.current_clamped(), Some(ViewerItem::Photo(3)));
        assert_eq!(nav.pos, 1);
        let stepped = nav.for_step(0, -1.0);
        assert_eq!(stepped.current(), Some(ViewerItem::Video(2)));
        assert_eq!(nav.pos, 1);
        let mut empty = ViewerNavigation::new(Vec::new(), 4, 0.0);
        assert_eq!(empty.current_clamped(), None);
    }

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

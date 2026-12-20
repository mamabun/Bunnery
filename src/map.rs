//! Map view: OpenStreetMap raster tiles with photo markers from EXIF and
//! iCloud Photos locations.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use egui::ColorImage;
use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontId, Id, Pos2, Rect, Sense, Stroke, StrokeKind,
    TextureHandle, TextureOptions, Ui, Vec2, pos2, vec2,
};

use crate::app::BunneryApp;
use crate::location::GeoPoint;
use crate::model::Photo;
use crate::ui::theme;
use crate::util;

type TileKey = (u8, u32, u32);
const TILE: f64 = 256.0;
const MAX_ZOOM: u8 = 18;
const MIN_ZOOM: u8 = 2;

// ---------------------------------------------------------------------------
// Tile loading (background threads, OpenStreetMap tiles, disk + memory cache)
// ---------------------------------------------------------------------------

struct TileJob {
    key: TileKey,
}

pub struct TileService {
    queue: Arc<(Mutex<VecDeque<TileJob>>, Condvar)>,
    rx: Receiver<(TileKey, Result<ColorImage, String>)>,
    pending: HashMap<TileKey, Instant>,
}

impl TileService {
    fn new(ctx: &egui::Context) -> Self {
        let queue = Arc::new((Mutex::new(VecDeque::<TileJob>::new()), Condvar::new()));
        let (result_tx, rx) = channel::<(TileKey, Result<ColorImage, String>)>();
        for index in 0..2 {
            let queue = queue.clone();
            let result_tx = result_tx.clone();
            let ctx = ctx.clone();
            let _ = std::thread::Builder::new()
                .name(format!("bunnery-map-{index}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let (lock, cv) = &*queue;
                            let mut jobs = lock.lock().unwrap_or_else(|e| e.into_inner());
                            loop {
                                if let Some(job) = jobs.pop_front() {
                                    break job;
                                }
                                jobs = cv.wait(jobs).unwrap_or_else(|e| e.into_inner());
                            }
                        };
                        let result = load_tile(job.key);
                        let _ = result_tx.send((job.key, result));
                        ctx.request_repaint();
                    }
                });
        }
        Self {
            queue,
            rx,
            pending: HashMap::new(),
        }
    }

    fn request(&mut self, key: TileKey) {
        if let std::collections::hash_map::Entry::Vacant(e) = self.pending.entry(key) {
            e.insert(Instant::now());
            let (lock, cv) = &*self.queue;
            lock.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_back(TileJob { key });
            cv.notify_one();
        }
    }

    fn cancel_stale(&mut self) {
        let cutoff = Instant::now() - Duration::from_secs(30);
        self.pending.retain(|_, started| *started >= cutoff);
    }

    fn take_results(&mut self) -> Vec<(TileKey, Result<ColorImage, String>)> {
        let mut out = Vec::new();
        while let Ok((key, result)) = self.rx.try_recv() {
            self.pending.remove(&key);
            out.push((key, result));
        }
        out
    }
}

fn tile_cache_path(key: TileKey) -> PathBuf {
    crate::util::app_data_dir()
        .join("map_tiles")
        .join(key.0.to_string())
        .join(key.1.to_string())
        .join(format!("{}.png", key.2))
}

const MAX_TILE_BYTES: usize = 2_000_000;
const MAX_TILE_CACHE_TEXTURES: usize = 512;

fn decode_tile_bytes(bytes: &[u8]) -> Result<ColorImage, String> {
    if bytes.len() > MAX_TILE_BYTES {
        return Err("tile is too large".to_string());
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(1024);
    limits.max_image_height = Some(1024);
    limits.max_alloc = Some(8 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().map_err(|e| e.to_string())?;
    if image.width() == 0 || image.height() == 0 || image.width() > 1024 || image.height() > 1024 {
        return Err("tile dimensions are invalid".to_string());
    }
    let rgba = image.to_rgba8();
    Ok(ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    ))
}

fn load_tile(key: TileKey) -> Result<ColorImage, String> {
    let cache_path = tile_cache_path(key);
    if let Ok(bytes) = std::fs::read(&cache_path) {
        if bytes.len() <= MAX_TILE_BYTES
            && let Ok(image) = decode_tile_bytes(&bytes)
        {
            return Ok(image);
        }
        let _ = std::fs::remove_file(&cache_path);
    }
    let bytes = fetch_tile_bytes(key)?;
    let image = decode_tile_bytes(&bytes)?;
    if let Some(parent) = cache_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = cache_path.with_extension(format!("png.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, &bytes).is_ok() {
        let _ = std::fs::rename(&tmp, &cache_path);
    }
    Ok(image)
}

fn fetch_tile_bytes(key: TileKey) -> Result<Vec<u8>, String> {
    // Origin-form path for the HTTPS request to tile.openstreetmap.org.
    let path = format!("/{}/{}/{}.png", key.0, key.1, key.2);
    http_get(
        &path,
        "Bunnery/0.1 (Windows photo gallery; OpenStreetMap map view)",
    )
}

#[cfg(windows)]
fn http_get(url: &str, agent: &str) -> Result<Vec<u8>, String> {
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WinHttpCloseHandle,
        WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    };
    use windows::core::PCWSTR;
    const HTTP_QUERY_STATUS_CODE: u32 = 19;
    const HTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    let agent_w = crate::util::wide(agent);
    let host_w = crate::util::wide("tile.openstreetmap.org");
    let verb_w = crate::util::wide("GET");
    let path_w = crate::util::wide(url);
    unsafe {
        let session = WinHttpOpen(
            PCWSTR(agent_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err("could not start WinHTTP".to_string());
        }
        let result = (|| -> Result<Vec<u8>, String> {
            let _ = WinHttpSetTimeouts(session, 5000, 5000, 8000, 8000);
            let connect = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), 443, 0);
            if connect.is_null() {
                return Err("could not connect to the tile server".to_string());
            }
            let result = (|| -> Result<Vec<u8>, String> {
                let request = WinHttpOpenRequest(
                    connect,
                    PCWSTR(verb_w.as_ptr()),
                    PCWSTR(path_w.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    std::ptr::null(),
                    WINHTTP_FLAG_SECURE,
                );
                if request.is_null() {
                    return Err("could not create the tile request".to_string());
                }
                let result = (|| -> Result<Vec<u8>, String> {
                    WinHttpSendRequest(request, None, None, 0, 0, 0)
                        .map_err(|e| format!("tile request failed: {e}"))?;
                    WinHttpReceiveResponse(request, std::ptr::null_mut())
                        .map_err(|e| format!("tile response failed: {e}"))?;
                    let mut status: u32 = 0;
                    let mut status_len = std::mem::size_of::<u32>() as u32;
                    WinHttpQueryHeaders(
                        request,
                        HTTP_QUERY_STATUS_CODE | HTTP_QUERY_FLAG_NUMBER,
                        PCWSTR::null(),
                        Some(&mut status as *mut u32 as *mut core::ffi::c_void),
                        &mut status_len,
                        std::ptr::null_mut(),
                    )
                    .map_err(|e| format!("tile status failed: {e}"))?;
                    if status != 200 {
                        return Err(format!("tile server returned HTTP {status}"));
                    }
                    let mut body = Vec::new();
                    let mut buffer = [0u8; 16_384];
                    loop {
                        let mut read = 0u32;
                        WinHttpReadData(
                            request,
                            buffer.as_mut_ptr() as *mut core::ffi::c_void,
                            buffer.len() as u32,
                            &mut read,
                        )
                        .map_err(|e| format!("tile read failed: {e}"))?;
                        if read == 0 {
                            break;
                        }
                        body.extend_from_slice(&buffer[..read as usize]);
                        if body.len() > 2_000_000 {
                            return Err("tile is too large".to_string());
                        }
                    }
                    Ok(body)
                })();
                let _ = WinHttpCloseHandle(request);
                result
            })();
            let _ = WinHttpCloseHandle(connect);
            result
        })();
        let _ = WinHttpCloseHandle(session);
        result
    }
}

#[cfg(not(windows))]
fn http_get(_url: &str, _agent: &str) -> Result<Vec<u8>, String> {
    Err("Map tiles are only available on Windows.".to_string())
}

// ---------------------------------------------------------------------------
// Web Mercator helpers
// ---------------------------------------------------------------------------

fn world_size(zoom: u8) -> f64 {
    TILE * 2f64.powi(zoom as i32)
}

fn lon_to_world_x(lon: f64, world: f64) -> f64 {
    (lon + 180.0) / 360.0 * world
}

fn lat_to_world_y(lat: f64, world: f64) -> f64 {
    let lat = lat.clamp(-85.05112878, 85.05112878);
    let sin = lat.to_radians().sin();
    (0.5 - ((1.0 + sin) / (1.0 - sin)).ln() / (4.0 * std::f64::consts::PI)) * world
}

fn world_x_to_lon(x: f64, world: f64) -> f64 {
    x / world * 360.0 - 180.0
}

fn world_y_to_lat(y: f64, world: f64) -> f64 {
    let n = std::f64::consts::PI - 2.0 * std::f64::consts::PI * y / world;
    n.sinh().atan().to_degrees()
}

// ---------------------------------------------------------------------------
// Map state and drawing
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum MapMarker {
    Photo(usize),
    Video(usize),
}

struct BubblePanel {
    items: Vec<MapMarker>,
    point: GeoPoint,
    open: bool,
}

pub struct MapState {
    center_lat: f64,
    center_lon: f64,
    zoom: u8,
    initialized: bool,
    tiles: HashMap<TileKey, TextureHandle>,
    failed: HashMap<TileKey, Instant>,
    service: TileService,
    panel: Option<BubblePanel>,
    panel_progress: f32,
    panel_last_frame: f64,
    pinch_remainder: f32,
}

impl MapState {
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            center_lat: 20.0,
            center_lon: 0.0,
            zoom: 2,
            initialized: false,
            tiles: HashMap::new(),
            failed: HashMap::new(),
            service: TileService::new(ctx),
            panel: None,
            panel_progress: 0.0,
            panel_last_frame: 0.0,
            pinch_remainder: 0.0,
        }
    }

    /// True when the location bubble panel is open.
    pub fn bubble_open(&self) -> bool {
        self.panel.as_ref().is_some_and(|panel| panel.open)
    }

    /// Close the location bubble panel with its slide-out animation.
    pub fn dismiss_bubble(&mut self) {
        if let Some(panel) = self.panel.as_mut() {
            panel.open = false;
        }
    }

    fn failed_recently(&self, key: &TileKey) -> bool {
        self.failed
            .get(key)
            .is_some_and(|at| at.elapsed() < Duration::from_secs(60))
    }
}

struct Cluster {
    pos: Pos2,
    members: Vec<(MapMarker, GeoPoint)>,
}

enum MapAction {
    None,
    OpenBubble {
        items: Vec<MapMarker>,
        point: GeoPoint,
    },
    CloseBubble,
    OpenPhoto {
        photo_index: usize,
        playlist: Vec<usize>,
    },
    OpenVideo {
        playlist: Vec<Photo>,
        pos: usize,
    },
}

fn fit_to_points(points: &[GeoPoint], rect: Rect) -> (f64, f64, u8) {
    if points.is_empty() {
        return (20.0, 0.0, 2);
    }
    let mut min_lat = f64::INFINITY;
    let mut max_lat = f64::NEG_INFINITY;
    let mut min_lon = f64::INFINITY;
    let mut max_lon = f64::NEG_INFINITY;
    for point in points {
        min_lat = min_lat.min(point.lat);
        max_lat = max_lat.max(point.lat);
        min_lon = min_lon.min(point.lon);
        max_lon = max_lon.max(point.lon);
    }
    let center_lat = (min_lat + max_lat) * 0.5;
    let center_lon = (min_lon + max_lon) * 0.5;
    let max_width = (rect.width() as f64 * 0.78).max(100.0);
    let max_height = (rect.height() as f64 * 0.78).max(100.0);
    for zoom in (MIN_ZOOM..=14).rev() {
        let world = world_size(zoom);
        let span_x = (lon_to_world_x(max_lon, world) - lon_to_world_x(min_lon, world)).abs();
        let span_y = (lat_to_world_y(min_lat, world) - lat_to_world_y(max_lat, world)).abs();
        if span_x <= max_width && span_y <= max_height {
            return (center_lat, center_lon, zoom);
        }
    }
    (center_lat, center_lon, MIN_ZOOM)
}

fn overlay_button(ui: &mut Ui, rect: Rect, label: &str, id: &str, active: bool) -> bool {
    let response = ui.interact(rect, Id::unique(id), Sense::click());
    let hovered = response.hovered();
    let fill = if active {
        Color32::from_rgb(0, 120, 212)
    } else if hovered {
        Color32::from_black_alpha(200)
    } else {
        Color32::from_black_alpha(165)
    };
    ui.painter().rect_filled(rect, CornerRadius::same(16), fill);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        theme::bold(13.0),
        Color32::WHITE,
    );
    response.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn poll_tiles(app: &mut BunneryApp, ctx: &egui::Context) {
    app.map.service.cancel_stale();
    app.map
        .failed
        .retain(|_, at| at.elapsed() < Duration::from_secs(60));
    let results = app.map.service.take_results();
    for (key, result) in results {
        match result {
            Ok(image) => {
                app.map.failed.remove(&key);
                let texture = ctx.load_texture(
                    format!("map-tile-{}-{}-{}", key.0, key.1, key.2),
                    image,
                    TextureOptions::LINEAR,
                );
                app.map.tiles.insert(key, texture);
                while app.map.tiles.len() > MAX_TILE_CACHE_TEXTURES {
                    let Some(oldest) = app.map.tiles.keys().next().copied() else {
                        break;
                    };
                    app.map.tiles.remove(&oldest);
                }
            }
            Err(e) => {
                crate::logging::warn(format!("map tile {:?} failed: {e}", key));
                app.map.failed.insert(key, Instant::now());
            }
        }
    }
}

/// Small map centered on one photo location, shown in the viewer info panel.
pub fn show_mini_map(
    app: &mut BunneryApp,
    ctx: &egui::Context,
    ui: &mut Ui,
    rect: Rect,
    point: GeoPoint,
) {
    if rect.width() < 20.0 || rect.height() < 20.0 {
        return;
    }
    poll_tiles(app, ctx);

    let zoom = 13u8;
    let world = world_size(zoom);
    let center_wx = lon_to_world_x(point.lon, world);
    let center_wy = lat_to_world_y(point.lat, world);
    let left = center_wx - rect.width() as f64 * 0.5;
    let top = center_wy - rect.height() as f64 * 0.5;

    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, CornerRadius::same(10), theme::map_background());

    let n = 1u64 << zoom;
    let tx0 = (left / TILE).floor() as i64 - 1;
    let tx1 = ((left + rect.width() as f64) / TILE).ceil() as i64 + 1;
    let ty0 = (top / TILE).floor() as i64 - 1;
    let ty1 = ((top + rect.height() as f64) / TILE).ceil() as i64 + 1;
    let mut requests: Vec<TileKey> = Vec::new();
    for ty in ty0.max(0)..=ty1.min(n as i64 - 1) {
        for tx in tx0..=tx1 {
            let wrapped = tx.rem_euclid(n as i64) as u32;
            let key: TileKey = (zoom, wrapped, ty as u32);
            let tile_pos = pos2(
                rect.left() + (tx as f64 * TILE - left) as f32,
                rect.top() + (ty as f64 * TILE - top) as f32,
            );
            let tile_rect =
                Rect::from_min_size(tile_pos, Vec2::splat((TILE as f32 + 0.6).max(1.0)));
            if let Some(texture) = app.map.tiles.get(&key) {
                painter.image(
                    texture.id(),
                    tile_rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else if !app.map.failed_recently(&key) {
                requests.push(key);
            }
        }
    }
    for key in requests {
        app.map.service.request(key);
    }

    // Marker at the photo location (the map is centered on it).
    let center = rect.center();
    painter.circle_filled(center + vec2(0.0, 1.0), 10.0, Color32::from_black_alpha(90));
    painter.circle_filled(center, 7.0, Color32::from_rgb(0, 120, 212));
    painter.circle_stroke(center, 7.0, Stroke::new(2.0, Color32::WHITE));

    // OpenStreetMap attribution (required by the tile usage policy).
    let credit = "© OpenStreetMap contributors";
    let credit_galley = painter.layout_no_wrap(
        credit.to_string(),
        FontId::proportional(9.5),
        Color32::from_white_alpha(235),
    );
    let credit_rect = Rect::from_min_size(
        pos2(
            rect.right() - credit_galley.size().x - 10.0,
            rect.bottom() - credit_galley.size().y - 6.0,
        ),
        credit_galley.size() + vec2(8.0, 4.0),
    );
    painter.rect_filled(
        credit_rect,
        CornerRadius::same(3),
        Color32::from_black_alpha(140),
    );
    painter.galley(
        credit_rect.min + vec2(4.0, 2.0),
        credit_galley,
        Color32::WHITE,
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(10),
        Stroke::new(
            1.0,
            if theme::is_light() {
                theme::separator()
            } else {
                Color32::from_white_alpha(32)
            },
        ),
        StrokeKind::Inside,
    );
}

fn ease_out(progress: f32) -> f32 {
    let p = progress.clamp(0.0, 1.0);
    1.0 - (1.0 - p).powi(3)
}

/// Change the zoom level while keeping the map point under `pointer` in place.
fn zoom_around(
    pointer: Pos2,
    map_rect: Rect,
    old_zoom: u8,
    new_zoom: u8,
    center_wx: &mut f64,
    center_wy: &mut f64,
) {
    let offset_x = pointer.x as f64 - map_rect.center().x as f64;
    let offset_y = pointer.y as f64 - map_rect.center().y as f64;
    let world = world_size(old_zoom);
    let anchor_wx = *center_wx + offset_x;
    let anchor_wy = *center_wy + offset_y;
    let new_world = world_size(new_zoom);
    let lon = world_x_to_lon(anchor_wx, world);
    let lat = world_y_to_lat(anchor_wy.clamp(0.0, world), world);
    *center_wx = lon_to_world_x(lon, new_world) - offset_x;
    *center_wy = lat_to_world_y(lat, new_world) - offset_y;
}

type MapCellMembers = Vec<(MapMarker, GeoPoint, Pos2)>;
type MapCells = HashMap<(i32, i32), MapCellMembers>;
type MapCellEntry = ((i32, i32), MapCellMembers);

pub fn show(app: &mut BunneryApp, ctx: &egui::Context, ui: &mut Ui) {
    poll_tiles(app, ctx);

    let map_rect = ui.available_rect_before_wrap();
    if map_rect.width() < 20.0 || map_rect.height() < 20.0 {
        return;
    }

    // Animate the location bubble panel in and out from the left.
    let now = ctx.input(|i| i.time);
    let dt = (now - app.map.panel_last_frame).clamp(0.0, 0.05) as f32;
    app.map.panel_last_frame = now;
    let panel_target = if app.map.panel.as_ref().is_some_and(|p| p.open) {
        1.0
    } else {
        0.0
    };
    let panel_factor = 1.0 - (-dt * 16.0).exp();
    app.map.panel_progress += (panel_target - app.map.panel_progress) * panel_factor;
    if (panel_target - app.map.panel_progress).abs() < 0.002 {
        app.map.panel_progress = panel_target;
        if panel_target == 0.0 {
            app.map.panel = None;
        }
    } else {
        ctx.request_repaint();
    }
    // Keep the item list beside the sidebar when its labels are expanded.
    let sidebar_extra = crate::ui::gallery::sidebar_width(app.sidebar_progress)
        - crate::ui::gallery::SIDEBAR_COLLAPSED;
    let panel_base_left = map_rect.left() + sidebar_extra;
    let panel_width = ((map_rect.width() - sidebar_extra) * 0.30).clamp(260.0, 340.0);
    let panel_ease = ease_out(app.map.panel_progress);
    let panel_x = panel_base_left - panel_width + (panel_width + 11.0) * panel_ease;
    let panel_rect = Rect::from_min_max(
        pos2(panel_x, map_rect.top() + 12.0),
        pos2(panel_x + panel_width, map_rect.bottom() - 12.0),
    );

    // Markers: located photos and videos that pass the active filters.
    let now_ms = chrono::Local::now().timestamp_millis();
    let mut markers: Vec<(MapMarker, GeoPoint)> = Vec::new();
    let mut seen_photos = std::collections::HashSet::new();
    for (index, photo) in app.photos.iter().enumerate() {
        if let Some(&point) = app.locations.get(&photo.key())
            && app.passes_filters_at(photo, false, now_ms)
        {
            let target = app.canonical_photo_index(index);
            if seen_photos.insert(target) {
                markers.push((MapMarker::Photo(target), point));
            }
        }
    }
    let mut seen_videos = std::collections::HashSet::new();
    for (index, video) in app.videos.iter().enumerate() {
        if let Some(&point) = app.locations.get(&video.key())
            && app.passes_filters_at(video, true, now_ms)
        {
            let target = app.canonical_video_index(index);
            if seen_videos.insert(target) {
                markers.push((MapMarker::Video(target), point));
            }
        }
    }

    if !app.map.initialized && !markers.is_empty() {
        let points: Vec<GeoPoint> = markers.iter().map(|(_, p)| *p).collect();
        let (lat, lon, zoom) = fit_to_points(&points, map_rect);
        app.map.center_lat = lat;
        app.map.center_lon = lon;
        app.map.zoom = zoom;
        app.map.initialized = true;
        ctx.request_repaint();
    }

    let zoom = app.map.zoom;
    let world = world_size(zoom);
    let mut center_wx = lon_to_world_x(app.map.center_lon, world);
    let mut center_wy = lat_to_world_y(app.map.center_lat, world);

    let response = ui.interact(map_rect, Id::unique("map_canvas"), Sense::click_and_drag());
    let panel_blocks = |p: Pos2| app.map.panel_progress > 0.5 && panel_rect.contains(p);
    let pointer_over_panel = ctx
        .input(|i| i.pointer.hover_pos())
        .is_some_and(panel_blocks);
    if response.dragged() && !pointer_over_panel {
        let delta = response.drag_delta();
        center_wx -= delta.x as f64;
        center_wy -= delta.y as f64;
    }

    // Scroll wheel zooms around the pointer.
    let pointer = ctx.input(|i| i.pointer.hover_pos());
    if response.hovered() && !pointer_over_panel {
        let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.2
            && let Some(pointer) = pointer
            && let Some(new_zoom) = zoom_step(zoom, scroll)
        {
            zoom_around(
                pointer,
                map_rect,
                zoom,
                new_zoom,
                &mut center_wx,
                &mut center_wy,
            );
            app.map.zoom = new_zoom;
        }
    }

    // Pinch zoom on a touch screen or touchpad, around the pinch point.
    let (pinch, pinch_pointer) = ctx.input(|i| {
        (
            i.zoom_delta(),
            i.multi_touch()
                .map(|touch| touch.center_pos)
                .or_else(|| i.pointer.hover_pos()),
        )
    });
    if (pinch - 1.0).abs() > 0.001
        && !app.settings_open
        && !app.filter_open
        && !app.view_open
        && !app.create_open
    {
        let pinch_pos = pinch_pointer.unwrap_or_else(|| map_rect.center());
        if map_rect.contains(pinch_pos) && !panel_blocks(pinch_pos) {
            app.map.pinch_remainder += pinch.log2();
            const PINCH_STEP: f32 = 0.5;
            let raw_steps = (app.map.pinch_remainder / PINCH_STEP).trunc() as i32;
            let steps = raw_steps.clamp(-1, 1);
            if steps != 0 {
                app.map.pinch_remainder -= steps as f32 * PINCH_STEP;
                let old_zoom = app.map.zoom;
                let new_zoom =
                    (old_zoom as i32 + steps).clamp(MIN_ZOOM as i32, MAX_ZOOM as i32) as u8;
                if new_zoom != old_zoom {
                    zoom_around(
                        pinch_pos,
                        map_rect,
                        old_zoom,
                        new_zoom,
                        &mut center_wx,
                        &mut center_wy,
                    );
                    app.map.zoom = new_zoom;
                    ctx.request_repaint();
                } else if old_zoom == MIN_ZOOM || old_zoom == MAX_ZOOM {
                    app.map.pinch_remainder = 0.0;
                }
            }
        }
    }

    let zoom = app.map.zoom;
    let world = world_size(zoom);
    let max_wy = world;
    center_wy = center_wy.clamp(0.0, max_wy);
    center_wx = center_wx.rem_euclid(world);

    // Save the camera. Point click actions adjust it below.
    app.map.center_lat = world_y_to_lat(center_wy, world);
    app.map.center_lon = world_x_to_lon(center_wx, world);

    let left = center_wx - map_rect.width() as f64 * 0.5;
    let top = center_wy - map_rect.height() as f64 * 0.5;

    let painter = ui.painter().with_clip_rect(map_rect);
    painter.rect_filled(map_rect, 0.0, theme::map_background());

    // Tiles.
    let n = 1u64 << zoom;
    let tx0 = (left / TILE).floor() as i64 - 1;
    let tx1 = ((left + map_rect.width() as f64) / TILE).ceil() as i64 + 1;
    let ty0 = (top / TILE).floor() as i64 - 1;
    let ty1 = ((top + map_rect.height() as f64) / TILE).ceil() as i64 + 1;
    let mut requests: Vec<TileKey> = Vec::new();
    for ty in ty0.max(0)..=ty1.min(n as i64 - 1) {
        for tx in tx0..=tx1 {
            let wrapped = tx.rem_euclid(n as i64) as u32;
            let key: TileKey = (zoom, wrapped, ty as u32);
            let tile_pos = pos2(
                map_rect.left() + (tx as f64 * TILE - left) as f32,
                map_rect.top() + (ty as f64 * TILE - top) as f32,
            );
            let tile_rect =
                Rect::from_min_size(tile_pos, Vec2::splat((TILE as f32 + 0.6).max(1.0)));
            if let Some(texture) = app.map.tiles.get(&key) {
                painter.image(
                    texture.id(),
                    tile_rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else if !app.map.failed_recently(&key) {
                requests.push(key);
            }
        }
    }
    for key in requests {
        app.map.service.request(key);
    }

    // Cluster markers on screen so nearby photos stack into one pin.
    let mut cells: MapCells = HashMap::new();
    for (marker, point) in &markers {
        let sx = map_rect.center().x + (lon_to_world_x(point.lon, world) - center_wx) as f32;
        let sy = map_rect.center().y + (lat_to_world_y(point.lat, world) - center_wy) as f32;
        let screen_pos = pos2(sx, sy);
        let cell = ((sx / 30.0).floor() as i32, (sy / 30.0).floor() as i32);
        cells
            .entry(cell)
            .or_default()
            .push((*marker, *point, screen_pos));
    }
    // Sort cells so the greedy merge order is the same on every repaint.
    // HashMap iteration order can change between frames, which made cluster
    // counts and positions jump while the map was idle.
    let mut cell_entries: Vec<MapCellEntry> = cells.into_iter().collect();
    cell_entries.sort_by_key(|(cell, _)| *cell);
    let mut clusters: Vec<Cluster> = Vec::with_capacity(cell_entries.len());
    for (_, members) in cell_entries {
        let mut sx = 0.0f32;
        let mut sy = 0.0f32;
        for (_, _, pos) in &members {
            sx += pos.x;
            sy += pos.y;
        }
        let count = members.len() as f32;
        clusters.push(Cluster {
            pos: pos2(sx / count, sy / count),
            members: members
                .into_iter()
                .map(|(marker, point, _)| (marker, point))
                .collect(),
        });
    }
    // Merge clusters that would overlap on screen, so every pin is easy to click.
    let mut merged: Vec<Cluster> = Vec::with_capacity(clusters.len());
    for cluster in clusters {
        let mut absorbed = false;
        for existing in merged.iter_mut() {
            if existing.pos.distance(cluster.pos) < 46.0 {
                let total = existing.members.len() as f32;
                let add = cluster.members.len() as f32;
                let sum = total + add;
                existing.pos = pos2(
                    (existing.pos.x * total + cluster.pos.x * add) / sum,
                    (existing.pos.y * total + cluster.pos.y * add) / sum,
                );
                existing.members.extend(cluster.members.iter().copied());
                absorbed = true;
                break;
            }
        }
        if !absorbed {
            merged.push(cluster);
        }
    }
    let clusters = merged;

    let pointer = ctx.input(|i| i.pointer.hover_pos());
    let mut hovered_cluster: Option<usize> = None;
    let mut action = MapAction::None;
    let mut close_bubble_requested = app.map.panel.as_ref().is_some_and(|p| p.open)
        && ctx.input(|i| i.key_pressed(egui::Key::Escape))
        && !app.settings_open
        && !app.filter_open
        && !app.view_open
        && !app.create_open
        && app.delete_confirm.is_none();
    for (index, cluster) in clusters.iter().enumerate() {
        let count = cluster.members.len();
        let radius = if count == 1 {
            7.0
        } else {
            (10.0 + (count as f32).sqrt() * 2.6).min(22.0)
        };
        let hovered = pointer
            .map(|p| {
                p.distance(cluster.pos) <= radius + 4.0 && map_rect.contains(p) && !panel_blocks(p)
            })
            .unwrap_or(false);
        if hovered {
            hovered_cluster = Some(index);
        }
        if hovered {
            painter.circle_filled(cluster.pos, radius + 5.0, Color32::from_white_alpha(36));
        }
        painter.circle_filled(cluster.pos, radius, Color32::from_rgb(0, 120, 212));
        painter.circle_stroke(cluster.pos, radius, Stroke::new(2.0, Color32::WHITE));
        if count > 1 {
            painter.text(
                cluster.pos,
                Align2::CENTER_CENTER,
                count.to_string(),
                theme::bold(11.0),
                Color32::WHITE,
            );
        }
        if response.clicked() && hovered {
            let mut items: Vec<(MapMarker, i64)> = cluster
                .members
                .iter()
                .map(|(marker, _)| {
                    let time = match *marker {
                        MapMarker::Photo(index) => app
                            .photos
                            .get(index)
                            .map(|photo| photo.timeline_time())
                            .unwrap_or(0),
                        MapMarker::Video(index) => app
                            .videos
                            .get(index)
                            .map(|video| video.timeline_time())
                            .unwrap_or(0),
                    };
                    (*marker, time)
                })
                .collect();
            items.sort_by_key(|item| std::cmp::Reverse(item.1));
            let items: Vec<MapMarker> = items.into_iter().map(|(marker, _)| marker).collect();
            action = MapAction::OpenBubble {
                items,
                point: cluster.members[0].1,
            };
        }
    }
    if response.clicked()
        && hovered_cluster.is_none()
        && app.map.panel.as_ref().is_some_and(|p| p.open)
        && !pointer.is_some_and(|p| panel_rect.contains(p))
    {
        action = MapAction::CloseBubble;
    }

    // Tooltip for the hovered cluster.
    if let (Some(index), Some(pointer)) = (hovered_cluster, pointer) {
        let cluster = &clusters[index];
        let lines = if cluster.members.len() == 1 {
            let (marker, point) = cluster.members[0];
            let name = match marker {
                MapMarker::Photo(i) => app.photos.get(i).map(|p| p.file_name()).unwrap_or_default(),
                MapMarker::Video(i) => app.videos.get(i).map(|p| p.file_name()).unwrap_or_default(),
            };
            format!("{}\n{:.5}, {:.5}", name, point.lat, point.lon)
        } else {
            format!(
                "{} items here\nClick to see the list",
                cluster.members.len()
            )
        };
        let galley =
            painter.layout_no_wrap(lines, FontId::proportional(12.0), theme::overlay_text());
        let tip_rect =
            Rect::from_min_size(pointer + vec2(14.0, 14.0), galley.size() + vec2(16.0, 12.0));
        let tip_rect = if tip_rect.right() > map_rect.right() - 8.0 {
            tip_rect.translate(vec2(map_rect.right() - 8.0 - tip_rect.right(), 0.0))
        } else {
            tip_rect
        };
        painter.rect_filled(
            tip_rect,
            CornerRadius::same(8),
            Color32::from_black_alpha(220),
        );
        painter.galley(tip_rect.min + vec2(8.0, 6.0), galley, theme::overlay_text());
    }

    // Overlay controls: fit, zoom in, zoom out.
    let mut fit_requested = false;
    let mut zoom_in_requested = false;
    let mut zoom_out_requested = false;
    let fit_rect = Rect::from_min_size(map_rect.min + vec2(16.0, 16.0), vec2(94.0, 32.0));
    if overlay_button(ui, fit_rect, "Fit photos", "map_fit", false) {
        fit_requested = true;
    }
    let zoom_in_rect = Rect::from_min_size(
        pos2(map_rect.right() - 58.0, map_rect.bottom() - 120.0),
        vec2(38.0, 38.0),
    );
    let zoom_out_rect = Rect::from_min_size(
        pos2(map_rect.right() - 58.0, map_rect.bottom() - 74.0),
        vec2(38.0, 38.0),
    );
    let plus_painter = ui.painter();
    let zoom_in = ui.interact(zoom_in_rect, Id::unique("map_zoom_in"), Sense::click());
    plus_painter.rect_filled(
        zoom_in_rect,
        CornerRadius::same(10),
        if zoom_in.hovered() {
            Color32::from_black_alpha(215)
        } else {
            Color32::from_black_alpha(165)
        },
    );
    plus_painter.text(
        zoom_in_rect.center(),
        Align2::CENTER_CENTER,
        "+",
        theme::bold(20.0),
        Color32::WHITE,
    );
    if zoom_in.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        zoom_in_requested = true;
    }
    let zoom_out = ui.interact(zoom_out_rect, Id::unique("map_zoom_out"), Sense::click());
    plus_painter.rect_filled(
        zoom_out_rect,
        CornerRadius::same(10),
        if zoom_out.hovered() {
            Color32::from_black_alpha(215)
        } else {
            Color32::from_black_alpha(165)
        },
    );
    plus_painter.text(
        zoom_out_rect.center(),
        Align2::CENTER_CENTER,
        "−",
        theme::bold(20.0),
        Color32::WHITE,
    );
    if zoom_out.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        zoom_out_requested = true;
    }

    // OpenStreetMap attribution (required by the tile usage policy).
    let credit = "© OpenStreetMap contributors";
    let credit_galley = painter.layout_no_wrap(
        credit.to_string(),
        FontId::proportional(11.0),
        Color32::from_white_alpha(230),
    );
    let credit_rect = Rect::from_min_size(
        pos2(
            map_rect.right() - credit_galley.size().x - 20.0,
            map_rect.bottom() - credit_galley.size().y - 12.0,
        ),
        credit_galley.size() + vec2(12.0, 6.0),
    );
    painter.rect_filled(
        credit_rect,
        CornerRadius::same(4),
        Color32::from_black_alpha(130),
    );
    painter.galley(
        credit_rect.min + vec2(6.0, 3.0),
        credit_galley,
        Color32::WHITE,
    );

    // Location bubble panel: a sliding list of items at the clicked place.
    if app.map.panel.is_some() && app.map.panel_progress > 0.001 {
        let panel_items = app
            .map
            .panel
            .as_ref()
            .map(|p| p.items.clone())
            .unwrap_or_default();
        let panel_point = app.map.panel.as_ref().map(|p| p.point);
        let rect = panel_rect;
        let visible = rect.intersect(map_rect);
        if visible.width() > 2.0 {
            let panel_painter = ui.painter().with_clip_rect(map_rect);
            theme::floating_panel(&panel_painter, rect);
            let header_h = 66.0;
            let title = if panel_items.len() == 1 {
                "1 item here".to_string()
            } else {
                format!("{} items here", panel_items.len())
            };
            let subtitle = panel_point
                .map(|point| format!("{:.4}, {:.4}", point.lat, point.lon))
                .unwrap_or_default();
            let close_rect = theme::panel_header(&panel_painter, rect, visible, &title, &subtitle);
            if theme::close_button(ui, close_rect, Id::unique("map_bubble_close"), "Close") {
                close_bubble_requested = true;
            }

            let list_rect = Rect::from_min_max(
                pos2(rect.left() + 8.0, rect.top() + header_h + 8.0),
                pos2(rect.right() - 8.0, rect.bottom() - 8.0),
            );
            let row_width = (list_rect.width() - 8.0).max(60.0);
            let row_height = 70.0;
            let mut clicked_marker: Option<MapMarker> = None;
            {
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(list_rect)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                child.set_clip_rect(list_rect.intersect(visible));
                egui::ScrollArea::vertical()
                    .id_salt("map_bubble_list")
                    .auto_shrink([false, false])
                    .show(&mut child, |ui| {
                        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                        ui.set_min_width(row_width);
                        for marker in &panel_items {
                            let (photo, is_video) = match *marker {
                                MapMarker::Photo(index) => (app.photos.get(index), false),
                                MapMarker::Video(index) => (app.videos.get(index), true),
                            };
                            let Some(photo) = photo else {
                                continue;
                            };
                            let (row_rect, response) =
                                ui.allocate_exact_size(vec2(row_width, row_height), Sense::click());
                            let hovered = response.hovered();
                            if hovered {
                                ui.painter().rect_filled(
                                    row_rect.shrink2(vec2(4.0, 3.0)),
                                    CornerRadius::same(10),
                                    theme::bg_tile_hover(),
                                );
                            }
                            let thumb_rect = Rect::from_min_size(
                                pos2(row_rect.left() + 10.0, row_rect.top() + 9.0),
                                Vec2::splat(52.0),
                            );
                            ui.painter().rect_filled(
                                thumb_rect,
                                CornerRadius::same(7),
                                theme::bg_tile(),
                            );
                            let id = photo.id();
                            let bucket =
                                crate::thumbs::bucket_for_size(52.0 * ctx.pixels_per_point());
                            if let Some(entry) = app.thumb_textures.get_mut(&id) {
                                entry.last_used = app.frame;
                                let (texture_id, texture_size, texture_bucket) =
                                    (entry.texture.id(), entry.texture.resolution(), entry.bucket);
                                draw_cover(
                                    &ui.painter().with_clip_rect(thumb_rect),
                                    texture_id,
                                    texture_size,
                                    thumb_rect,
                                );
                                if texture_bucket != bucket {
                                    app.thumbs.request(
                                        id,
                                        &photo.path,
                                        photo.date_modified,
                                        photo.size,
                                        bucket,
                                    );
                                }
                            } else {
                                app.thumbs.request(
                                    id,
                                    &photo.path,
                                    photo.date_modified,
                                    photo.size,
                                    bucket,
                                );
                                let icon_rect =
                                    Rect::from_center_size(thumb_rect.center(), Vec2::splat(24.0));
                                if is_video {
                                    crate::ui::icons::film(
                                        ui.painter(),
                                        icon_rect,
                                        theme::text_dim(),
                                    );
                                } else {
                                    crate::ui::icons::photos(
                                        ui.painter(),
                                        icon_rect,
                                        theme::text_dim(),
                                    );
                                }
                            }
                            if is_video {
                                let badge =
                                    pos2(thumb_rect.right() - 10.0, thumb_rect.bottom() - 10.0);
                                ui.painter().circle_filled(
                                    badge,
                                    10.0,
                                    Color32::from_black_alpha(170),
                                );
                                ui.painter().add(egui::Shape::convex_polygon(
                                    vec![
                                        badge + vec2(-3.0, -4.5),
                                        badge + vec2(-3.0, 4.5),
                                        badge + vec2(4.5, 0.0),
                                    ],
                                    Color32::WHITE,
                                    Stroke::NONE,
                                ));
                            }
                            let text_left = thumb_rect.right() + 12.0;
                            let text_right = row_rect.right() - 10.0;
                            let name_clip = Rect::from_min_max(
                                pos2(text_left, row_rect.top() + 10.0),
                                pos2(text_right, row_rect.top() + 40.0),
                            );
                            let name_painter = ui.painter().with_clip_rect(name_clip);
                            name_painter.text(
                                pos2(text_left, row_rect.top() + 25.0),
                                Align2::LEFT_CENTER,
                                photo.file_name(),
                                theme::bold(13.5),
                                theme::text(),
                            );
                            let meta = if is_video {
                                format!("Video  ·  {}", util::date_label(photo.timeline_time()))
                            } else {
                                util::date_label(photo.timeline_time())
                            };
                            let meta_clip = Rect::from_min_max(
                                pos2(text_left, row_rect.top() + 42.0),
                                pos2(text_right, row_rect.bottom() - 4.0),
                            );
                            ui.painter().with_clip_rect(meta_clip).text(
                                pos2(text_left, row_rect.top() + 50.0),
                                Align2::LEFT_CENTER,
                                meta,
                                FontId::proportional(11.5),
                                theme::text_dim(),
                            );
                            if hovered {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            if response.clicked() {
                                clicked_marker = Some(*marker);
                            }
                        }
                    });
            }

            if let Some(marker) = clicked_marker {
                match marker {
                    MapMarker::Photo(index) => {
                        let playlist: Vec<usize> = panel_items
                            .iter()
                            .filter_map(|item| match item {
                                MapMarker::Photo(photo_index) => Some(*photo_index),
                                _ => None,
                            })
                            .collect();
                        action = MapAction::OpenPhoto {
                            photo_index: index,
                            playlist,
                        };
                    }
                    MapMarker::Video(index) => {
                        let mut playlist: Vec<Photo> = Vec::new();
                        let mut pos = 0usize;
                        for item in &panel_items {
                            if let MapMarker::Video(video_index) = item {
                                if *video_index == index {
                                    pos = playlist.len();
                                }
                                if let Some(video) = app.videos.get(*video_index) {
                                    playlist.push(video.clone());
                                }
                            }
                        }
                        if !playlist.is_empty() {
                            action = MapAction::OpenVideo { playlist, pos };
                        }
                    }
                }
            }
        }
    }

    // Empty message.
    if markers.is_empty() {
        let center = map_rect.center();
        let (title, subtitle) = if app.locations.is_empty() {
            (
                "No locations yet",
                if app.indexing {
                    "Reading locations from photo files and iCloud Photos…"
                } else {
                    "Photos and videos with GPS data from EXIF or iCloud Photos appear here."
                },
            )
        } else {
            (
                "No located items match the current filters",
                "Change or clear the filter to see more places.",
            )
        };
        let painter = ui.painter();
        painter.rect_filled(
            Rect::from_center_size(center, vec2(520.0, 96.0)),
            CornerRadius::same(14),
            Color32::from_black_alpha(170),
        );
        painter.text(
            center + vec2(0.0, -16.0),
            Align2::CENTER_CENTER,
            title,
            theme::bold(18.0),
            theme::overlay_text(),
        );
        painter.text(
            center + vec2(0.0, 14.0),
            Align2::CENTER_CENTER,
            subtitle,
            FontId::proportional(13.0),
            theme::overlay_text_dim(),
        );
    }

    if fit_requested {
        let points: Vec<GeoPoint> = markers.iter().map(|(_, p)| *p).collect();
        let (lat, lon, z) = fit_to_points(&points, map_rect);
        app.map.center_lat = lat;
        app.map.center_lon = lon;
        app.map.zoom = z;
        app.map.initialized = true;
    }
    if zoom_in_requested {
        app.map.zoom = (app.map.zoom + 1).min(MAX_ZOOM);
    }
    if zoom_out_requested {
        app.map.zoom = app.map.zoom.saturating_sub(1).max(MIN_ZOOM);
    }
    if close_bubble_requested {
        action = MapAction::CloseBubble;
    }

    match action {
        MapAction::None => {}
        MapAction::OpenBubble { items, point } => {
            app.map.panel = Some(BubblePanel {
                items,
                point,
                open: true,
            });
            ctx.request_repaint();
        }
        MapAction::CloseBubble => {
            app.map.dismiss_bubble();
            ctx.request_repaint();
        }
        MapAction::OpenPhoto {
            photo_index,
            playlist,
        } => app.open_photo_in_viewer_list(ctx, photo_index, playlist),
        MapAction::OpenVideo { playlist, pos } => app.open_video_in_viewer_list(ctx, playlist, pos),
    }

    if !markers.is_empty() {
        ctx.request_repaint_after(std::time::Duration::from_millis(120));
    }
}

fn draw_cover(painter: &egui::Painter, texture_id: egui::TextureId, size: [usize; 2], rect: Rect) {
    let image_w = size[0].max(1) as f32;
    let image_h = size[1].max(1) as f32;
    let image_aspect = image_w / image_h;
    let rect_aspect = rect.width() / rect.height().max(1.0);
    let uv = if image_aspect > rect_aspect {
        let visible = rect_aspect / image_aspect;
        Rect::from_min_max(
            pos2((1.0 - visible) * 0.5, 0.0),
            pos2((1.0 + visible) * 0.5, 1.0),
        )
    } else {
        let visible = image_aspect / rect_aspect;
        Rect::from_min_max(
            pos2(0.0, (1.0 - visible) * 0.5),
            pos2(1.0, (1.0 + visible) * 0.5),
        )
    };
    painter.image(texture_id, rect, uv, Color32::WHITE);
}

fn zoom_step(zoom: u8, scroll: f32) -> Option<u8> {
    if scroll > 0.0 {
        (zoom < MAX_ZOOM).then_some(zoom + 1)
    } else {
        (zoom > MIN_ZOOM).then_some(zoom - 1)
    }
}

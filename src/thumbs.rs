use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use egui::{Color32, ColorImage};
use image::{DynamicImage, ImageDecoder, ImageReader};

use crate::cache::ThumbCache;
use crate::util::{THUMB_CACHE_VERSION, path_key};

/// Thumbnail size ranges, in pixels. A tile asks for the smallest range that
/// covers its on-screen size; the cache keeps one entry per range.
pub const THUMB_BUCKETS: [u32; 4] = [128, 256, 384, 512];

/// The smallest thumbnail size range that covers `px` pixels.
pub fn bucket_for_size(px: f32) -> u32 {
    THUMB_BUCKETS
        .iter()
        .copied()
        .find(|&bucket| bucket as f32 >= px)
        .unwrap_or(*THUMB_BUCKETS.last().unwrap())
}
/// Longest side kept for the viewer. Keeps memory sane for very large photos.
const VIEWER_MAX_SIDE: u32 = 2560;

/// PSD and XCF decoding can allocate large buffers. Run those one at a time.
pub(crate) static HEAVY_DECODE: Mutex<()> = Mutex::new(());

/// Caps for the native image decoders. The image crate checks dimensions and
/// allocation limits, but its output buffer is allocated before those checks,
/// so we also check the size ourselves before decoding.
const MAX_DECODE_SIDE: u32 = 32768;
const MAX_DECODE_BYTES: u64 = 256 * 1024 * 1024;

fn image_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_SIDE);
    limits.max_image_height = Some(MAX_DECODE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    limits
}

fn check_decoded_size(width: u32, height: u32, total_bytes: u64) -> Result<(), String> {
    if width == 0
        || height == 0
        || width > MAX_DECODE_SIDE
        || height > MAX_DECODE_SIDE
        || total_bytes > MAX_DECODE_BYTES
    {
        return Err("the image is too large".to_string());
    }
    Ok(())
}

fn windows_codec_image(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some(
            "heic"
                | "heif"
                | "avif"
                | "cr2"
                | "cr3"
                | "crw"
                | "dng"
                | "nef"
                | "nrw"
                | "arw"
                | "srf"
                | "sr2"
                | "raf"
                | "rw2"
                | "orf"
                | "pef"
                | "srw"
                | "raw"
                | "rwl"
                | "3fr"
                | "erf"
                | "mef"
                | "mos"
                | "mrw"
                | "x3f"
        )
    )
}

/// Decode an image file, apply its EXIF orientation and return the pixels.
/// HEIC, HEIF, AVIF and RAW formats use the Windows image codecs.
pub fn decode_image(path: &Path) -> Result<DynamicImage, String> {
    let native = (|| -> Result<DynamicImage, String> {
        let mut reader = ImageReader::open(path)
            .map_err(|e| e.to_string())?
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        reader.limits(image_limits());
        let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
        let (width, height) = decoder.dimensions();
        check_decoded_size(width, height, decoder.total_bytes())?;
        let orientation = decoder.orientation().ok();
        let mut image = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
        if let Some(orientation) = orientation {
            image.apply_orientation(orientation);
        }
        Ok(image)
    })();
    match native {
        Ok(image) => Ok(image),
        Err(error) => {
            if windows_codec_image(path) {
                // Windows decodes HEIC/HEIF with the container rotation
                // already applied, so do not apply the EXIF tag again.
                crate::winimage::decode_image(path)
            } else if crate::util::is_psd_path(path) {
                crate::psd::decode_image(path)
            } else if crate::util::is_xcf_path(path) {
                crate::xcf::decode_image(path)
            } else {
                Err(error)
            }
        }
    }
}

fn to_color_image(image: &DynamicImage) -> ColorImage {
    let width = image.width() as usize;
    let height = image.height() as usize;
    match image {
        DynamicImage::ImageRgb8(rgb) => {
            let mut pixels = Vec::with_capacity(width * height);
            for pixel in rgb.pixels() {
                pixels.push(Color32::from_rgb(pixel[0], pixel[1], pixel[2]));
            }
            ColorImage::new([width, height], pixels)
        }
        DynamicImage::ImageRgba8(rgba) => {
            let mut pixels = Vec::with_capacity(width * height);
            for pixel in rgba.pixels() {
                pixels.push(Color32::from_rgba_unmultiplied(
                    pixel[0], pixel[1], pixel[2], pixel[3],
                ));
            }
            ColorImage::new([width, height], pixels)
        }
        _ => {
            let rgba = image.to_rgba8();
            ColorImage::from_rgba_unmultiplied([width, height], rgba.as_raw())
        }
    }
}

/// Read the EXIF orientation without decoding the pixels.
fn read_orientation(path: &Path) -> Option<image::metadata::Orientation> {
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    reader.limits(image_limits());
    let mut decoder = reader.into_decoder().ok()?;
    decoder.orientation().ok()
}

/// Decode an image and shrink it so its longest side is at most `max_side`.
/// Large JPEG, PNG, TIFF, HEIC and RAW files use the Windows codec scaler,
/// which avoids a full-size pixel buffer. Other formats fall back to the
/// normal decoder and a resize.
pub fn decode_image_scaled(path: &Path, max_side: u32) -> Result<DynamicImage, String> {
    let dimensions = image_dimensions_for(path);
    let large = dimensions.is_some_and(|(width, height)| width.max(height) > max_side);
    if !large {
        return decode_image(path);
    }
    let orientation = if windows_codec_image(path) {
        None
    } else {
        read_orientation(path)
    };
    match crate::winimage::decode_image_scaled(path, max_side) {
        Ok(mut image) => {
            if let Some(orientation) = orientation {
                image.apply_orientation(orientation);
            }
            if image.width().max(image.height()) > max_side {
                image = image.thumbnail(max_side, max_side);
            }
            Ok(image)
        }
        Err(_) => {
            let mut image = decode_image(path)?;
            if image.width().max(image.height()) > max_side {
                image = image.thumbnail(max_side, max_side);
            }
            Ok(image)
        }
    }
}

/// Decode an image and shrink it so its shorter side is at least `min_side`.
/// This keeps enough pixels for a center-cropped square thumbnail without
/// decoding the full image.
fn image_dimensions_for(path: &Path) -> Option<(u32, u32)> {
    image::image_dimensions(path)
        .ok()
        .or_else(|| {
            if crate::util::is_psd_path(path) {
                crate::psd::image_dimensions(path)
            } else if crate::util::is_xcf_path(path) {
                crate::xcf::image_dimensions(path)
            } else {
                None
            }
        })
        .or_else(|| crate::winimage::image_dimensions(path))
}

fn cover_target(width: u32, height: u32, min_side: u32) -> (u32, u32) {
    let short = width.min(height).max(1);
    let scale = if short > min_side {
        min_side as f64 / short as f64
    } else {
        1.0
    };
    let mut target_width = ((width as f64 * scale).round() as u32).max(1);
    let mut target_height = ((height as f64 * scale).round() as u32).max(1);
    // Keep extreme panoramas from asking for a very wide scaled image.
    let longest = target_width.max(target_height);
    if longest > 4096 {
        let cap = 4096.0 / longest as f64;
        target_width = ((target_width as f64 * cap).round() as u32).max(1);
        target_height = ((target_height as f64 * cap).round() as u32).max(1);
    }
    (target_width, target_height)
}

fn decode_image_cover(path: &Path, min_side: u32) -> Result<DynamicImage, String> {
    let dimensions = image_dimensions_for(path);
    let Some((width, height)) = dimensions else {
        return decode_image(path);
    };
    if width.min(height) <= min_side && width.max(height) <= 4096 {
        return decode_image(path);
    }
    let (target_width, target_height) = cover_target(width, height, min_side);
    let orientation = if windows_codec_image(path) {
        None
    } else {
        read_orientation(path)
    };
    match crate::winimage::decode_image_scaled_to(path, target_width, target_height) {
        Ok(mut image) => {
            if let Some(orientation) = orientation {
                image.apply_orientation(orientation);
            }
            Ok(image)
        }
        Err(_) => {
            let mut image = decode_image(path)?;
            let (width, height) = cover_target(image.width(), image.height(), min_side);
            if width != image.width() || height != image.height() {
                image = image.thumbnail(width, height);
            }
            Ok(image)
        }
    }
}

/// Center-crop to a square and shrink to the size range. Small images are not
/// enlarged. The crop is a view, so a large photo does not make an extra
/// square copy before it is shrunk.
fn make_square_thumb(image: &DynamicImage, bucket: u32) -> ColorImage {
    let (w, h) = (image.width(), image.height());
    let side = w.min(h).max(1);
    let x = (w - side) / 2;
    let y = (h - side) / 2;
    let size = side.min(bucket) as usize;
    let cropped = image::imageops::crop_imm(image, x, y, side, side);
    let small = image::imageops::thumbnail(&*cropped, size as u32, size as u32);
    ColorImage::from_rgba_unmultiplied([size, size], small.as_raw())
}

enum ThumbFailure {
    /// The photo is stored online only and this was a local-first request.
    CloudOnly,
    /// Downloading the online-only photo failed.
    CloudFailed,
    Decode,
}

/// Use iCloud's pre-cached thumbnail when it is available. Returns None when
/// the thumbnail is too small for a local photo and the original should be
/// decoded instead.
fn load_icloud_thumb(
    cache: &ThumbCache,
    job: &Job,
    key: &str,
    thumb_path: &Path,
    allow_small: bool,
) -> Result<Option<ColorImage>, String> {
    let file_len = std::fs::metadata(thumb_path)
        .map_err(|e| e.to_string())?
        .len();
    if file_len > MAX_DECODE_BYTES {
        return Ok(None);
    }
    let header_dims = image_dimensions_for(thumb_path);
    if let Some((width, height)) = header_dims {
        check_decoded_size(width, height, width as u64 * height as u64 * 4)?;
        if !allow_small && width.min(height) < job.bucket {
            return Ok(None);
        }
    }
    let data = std::fs::read(thumb_path).map_err(|e| e.to_string())?;
    let image = decode_image(thumb_path)?;
    let width = image.width();
    let height = image.height();
    let min_side = width.min(height);
    let max_side = width.max(height);
    let is_jpeg = data.starts_with(&[0xFF, 0xD8]);
    let fits_bucket = min_side >= job.bucket && max_side <= job.bucket.saturating_mul(2);
    if is_jpeg && fits_bucket && header_dims == Some((width, height)) {
        if let Err(e) = cache.store_jpeg(
            key,
            job.modified,
            job.size,
            THUMB_CACHE_VERSION,
            job.bucket,
            width,
            height,
            &data,
        ) {
            crate::logging::warn(format!("could not save a thumbnail: {e}"));
        }
        return Ok(Some(to_color_image(&image)));
    }
    if allow_small || min_side >= job.bucket {
        return match save_thumb(cache, job, key, image) {
            Ok(image) => Ok(Some(image)),
            Err(_) => Ok(None),
        };
    }
    Ok(None)
}

fn load_or_make_thumb(
    job: &Job,
    cache: &ThumbCache,
    allow_download: bool,
) -> Result<ColorImage, ThumbFailure> {
    let key = path_key(&job.path);
    if let Some(image) = cache.load(
        &key,
        job.modified,
        job.size,
        THUMB_CACHE_VERSION,
        job.bucket,
    ) {
        return Ok(image);
    }
    let is_video = crate::util::is_video_path(&job.path);
    let online = crate::cloud::is_online_only(&job.path);
    // iCloud keeps small previews of many cloud files. Use one before
    // opening or downloading the original, then store it in our own cache.
    if let Some(thumb_path) = crate::icloud::thumbnail_for_path(&job.path) {
        match load_icloud_thumb(cache, job, &key, &thumb_path, online || is_video) {
            Ok(Some(image)) => return Ok(image),
            Ok(None) => {}
            Err(e) => crate::logging::warn(format!(
                "could not use iCloud thumbnail for {}: {e}",
                job.path.display()
            )),
        }
    }
    if online {
        if !allow_download {
            return Err(ThumbFailure::CloudOnly);
        }
        // A video poster frame often comes from the shell without the need to
        // download the whole video. Try that before a full download.
        if is_video && let Ok(image) = crate::winimage::video_thumbnail(&job.path, job.bucket) {
            return save_thumb(cache, job, &key, image);
        }
        // Cloud jobs download the photo, then make its thumbnail.
        if let Err(e) = crate::cloud::hydrate(&job.path) {
            crate::logging::warn(format!("could not download {}: {e}", job.path.display()));
            return Err(ThumbFailure::CloudFailed);
        }
    }

    let image = if is_video {
        crate::winimage::video_thumbnail(&job.path, job.bucket).map_err(|e| {
            crate::logging::warn(format!(
                "could not make a video thumbnail for {}: {e}",
                job.path.display()
            ));
            ThumbFailure::Decode
        })?
    } else {
        decode_image_cover(&job.path, job.bucket).map_err(|e| {
            crate::logging::warn(format!("could not decode {}: {e}", job.path.display()));
            ThumbFailure::Decode
        })?
    };
    save_thumb(cache, job, &key, image)
}

/// Shrink a decoded image to the job's size range and save it in the
/// compressed thumbnail database.
fn save_thumb(
    cache: &ThumbCache,
    job: &Job,
    key: &str,
    image: DynamicImage,
) -> Result<ColorImage, ThumbFailure> {
    let color = make_square_thumb(&image, job.bucket);
    drop(image);
    if let Err(e) = cache.store(
        key,
        job.modified,
        job.size,
        THUMB_CACHE_VERSION,
        job.bucket,
        &color,
    ) {
        crate::logging::warn(format!("could not save a thumbnail: {e}"));
    }
    Ok(color)
}

// ---------------------------------------------------------------------------
// Grid thumbnails: a small pool of workers fed from a shared queue.
// ---------------------------------------------------------------------------

struct Job {
    id: u64,
    bucket: u32,
    path: PathBuf,
    modified: i64,
    size: u64,
}

/// At most this many cloud downloads run at the same time, so local photos
/// always have a free worker.
const MAX_CLOUD_DOWNLOADS: usize = 2;

struct Queue {
    /// Local photos and cloud-placeholder checks. Always handled first.
    local_jobs: VecDeque<Job>,
    /// Online-only photos to download for tiles in view.
    cloud_jobs: VecDeque<Job>,
    /// (id, size range) pairs that are queued, in flight, or not yet collected.
    waiting: HashSet<(u64, u32)>,
    /// Cloud photo ids that are currently in view. Cloud jobs for other ids
    /// are dropped before they start.
    wanted_cloud: HashSet<u64>,
    /// Local thumbnails that are currently in view. Queued jobs for other
    /// photos (for example from before a jump to another date) are dropped.
    wanted_local: HashSet<(u64, u32)>,
    cloud_in_flight: usize,
    shutdown: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    cv: Condvar,
    results: Mutex<Vec<ThumbResult>>,
    cache: ThumbCache,
    prune_running: AtomicBool,
    clear_running: AtomicBool,
    ctx: egui::Context,
}

pub enum ThumbResult {
    Ready {
        id: u64,
        bucket: u32,
        image: ColorImage,
    },
    /// Stored online only; show a cloud placeholder while it downloads.
    CloudOnly {
        id: u64,
        bucket: u32,
    },
    /// Downloading the cloud photo failed.
    CloudFailed {
        id: u64,
        bucket: u32,
    },
    Failed {
        id: u64,
        bucket: u32,
    },
}

pub struct ThumbService {
    shared: Arc<Shared>,
}

impl ThumbService {
    pub fn new(ctx: &egui::Context) -> Self {
        let cache = ThumbCache::new(crate::util::app_data_dir().join("thumbnails.db"));
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 8);
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue {
                local_jobs: VecDeque::new(),
                cloud_jobs: VecDeque::new(),
                waiting: HashSet::new(),
                wanted_cloud: HashSet::new(),
                wanted_local: HashSet::new(),
                cloud_in_flight: 0,
                shutdown: false,
            }),
            cv: Condvar::new(),
            results: Mutex::new(Vec::new()),
            cache,
            prune_running: AtomicBool::new(false),
            clear_running: AtomicBool::new(false),
            ctx: ctx.clone(),
        });
        for index in 0..workers {
            let shared = shared.clone();
            let _ = std::thread::Builder::new()
                .name(format!("bunnery-thumb-{index}"))
                .spawn(move || worker_loop(shared));
        }
        Self { shared }
    }

    /// Delete every stored thumbnail and compact the database on a background
    /// thread so the window stays responsive. The grid makes new thumbnails
    /// when needed.
    pub fn clear_cache(&self) -> Result<(), String> {
        if self.shared.clear_running.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let shared = self.shared.clone();
        let cache = self.shared.cache.clone();
        let spawned = std::thread::Builder::new()
            .name("bunnery-thumb-clear".to_string())
            .spawn(move || {
                match cache.clear() {
                    Ok(()) => crate::logging::info("maintenance: cleared the thumbnail cache"),
                    Err(e) => {
                        crate::logging::warn(format!("could not clear the thumbnail cache: {e}"))
                    }
                }
                shared.clear_running.store(false, Ordering::Release);
            });
        if let Err(e) = spawned {
            self.shared.clear_running.store(false, Ordering::Release);
            return Err(format!("could not start the thumbnail cache clear: {e}"));
        }
        Ok(())
    }

    /// True before the first cleanup of old cached thumbnails has completed.
    pub fn cleanup_pending(&self) -> bool {
        self.shared.cache.cleanup_pending()
    }

    /// Remove cached thumbnails that are not in the live photo map. Runs on a
    /// background thread so the grid stays responsive.
    pub fn prune_cache(&self, live: HashMap<String, (i64, u64)>) {
        if self.shared.prune_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let shared = self.shared.clone();
        let cache = self.shared.cache.clone();
        let spawned = std::thread::Builder::new()
            .name("bunnery-thumb-prune".to_string())
            .spawn(move || {
                match cache.prune(&live) {
                    Ok((removed, vacuumed)) => crate::logging::info(format!(
                        "thumbnail cache: removed {removed} stale rows; compacted={vacuumed}"
                    )),
                    Err(e) => {
                        crate::logging::warn(format!("could not clean the thumbnail cache: {e}"))
                    }
                }
                shared.prune_running.store(false, Ordering::Release);
            });
        if let Err(e) = spawned {
            self.shared.prune_running.store(false, Ordering::Release);
            crate::logging::warn(format!("could not start the thumbnail cleanup: {e}"));
        }
    }

    /// Ask for a thumbnail with local priority. Does nothing when the same id
    /// and size range are already queued or being made. Online-only photos are
    /// reported back as `CloudOnly` and are not downloaded.
    pub fn request(&self, id: u64, path: &Path, modified: i64, size: u64, bucket: u32) {
        self.enqueue(id, path, modified, size, bucket, false);
    }

    /// Ask to download an online-only photo and make its thumbnail. Cloud jobs
    /// run only when no local job is waiting.
    pub fn request_cloud(&self, id: u64, path: &Path, modified: i64, size: u64, bucket: u32) {
        self.enqueue(id, path, modified, size, bucket, true);
    }

    fn enqueue(&self, id: u64, path: &Path, modified: i64, size: u64, bucket: u32, cloud: bool) {
        let mut queue = self.shared.queue.lock().unwrap();
        if queue.shutdown || !queue.waiting.insert((id, bucket)) {
            return;
        }
        let job = Job {
            id,
            bucket,
            path: path.to_path_buf(),
            modified,
            size,
        };
        if cloud {
            queue.cloud_jobs.push_back(job);
        } else {
            queue.local_jobs.push_back(job);
        }
        self.shared.cv.notify_one();
    }

    /// Tell the workers which cloud photos are in view right now. Queued cloud
    /// jobs for other photos are dropped before they start.
    pub fn set_wanted_cloud(&self, ids: &HashSet<u64>) {
        let mut queue = self.shared.queue.lock().unwrap();
        queue.wanted_cloud.clear();
        queue.wanted_cloud.extend(ids.iter().copied());
    }

    /// Tell the workers which local thumbnails are in view right now. Queued
    /// local jobs for other tiles are dropped, so a jump to another date does
    /// not wait behind thumbnails from the old view.
    pub fn set_wanted_local(&self, wanted: &HashSet<(u64, u32)>) {
        let mut queue = self.shared.queue.lock().unwrap();
        queue.wanted_local.clear();
        queue.wanted_local.extend(wanted.iter().copied());
        prune_local_jobs(&mut queue);
    }

    /// Collect finished thumbnails. Frees the ids so they can be requested again.
    pub fn take_results(&self) -> Vec<ThumbResult> {
        let mut results = self.shared.results.lock().unwrap();
        let taken = std::mem::take(&mut *results);
        drop(results);
        if !taken.is_empty() {
            let mut queue = self.shared.queue.lock().unwrap();
            for result in &taken {
                let (id, bucket) = match result {
                    ThumbResult::Ready { id, bucket, .. }
                    | ThumbResult::CloudOnly { id, bucket }
                    | ThumbResult::CloudFailed { id, bucket }
                    | ThumbResult::Failed { id, bucket } => (*id, *bucket),
                };
                queue.waiting.remove(&(id, bucket));
            }
        }
        taken
    }
}

impl Drop for ThumbService {
    fn drop(&mut self) {
        let mut queue = self.shared.queue.lock().unwrap();
        queue.shutdown = true;
        queue.local_jobs.clear();
        queue.cloud_jobs.clear();
        self.shared.cv.notify_all();
    }
}

/// Drop queued local jobs that are no longer in view, and free their waiting
/// keys so those tiles can be requested again when they come back in view.
fn prune_local_jobs(queue: &mut Queue) {
    let queued = std::mem::take(&mut queue.local_jobs);
    for job in queued {
        let key = (job.id, job.bucket);
        if queue.wanted_local.contains(&key) {
            queue.local_jobs.push_back(job);
        } else {
            queue.waiting.remove(&key);
        }
    }
}

fn worker_loop(shared: Arc<Shared>) {
    loop {
        // Local jobs always go first. Cloud downloads run only when no local
        // job is waiting, and only a few at a time.
        let (job, is_cloud) = {
            let mut queue = shared.queue.lock().unwrap();
            loop {
                if queue.shutdown {
                    return;
                }
                if let Some(job) = queue.local_jobs.pop_front() {
                    break (job, false);
                }
                if queue.cloud_in_flight < MAX_CLOUD_DOWNLOADS
                    && let Some(job) = queue.cloud_jobs.pop_front()
                {
                    if !queue.wanted_cloud.contains(&job.id) {
                        queue.waiting.remove(&(job.id, job.bucket));
                        continue;
                    }
                    queue.cloud_in_flight += 1;
                    break (job, true);
                }
                queue = shared.cv.wait(queue).unwrap();
            }
        };
        let result = match load_or_make_thumb(&job, &shared.cache, is_cloud) {
            Ok(image) => ThumbResult::Ready {
                id: job.id,
                bucket: job.bucket,
                image,
            },
            Err(ThumbFailure::CloudOnly) => ThumbResult::CloudOnly {
                id: job.id,
                bucket: job.bucket,
            },
            Err(ThumbFailure::CloudFailed) => ThumbResult::CloudFailed {
                id: job.id,
                bucket: job.bucket,
            },
            Err(ThumbFailure::Decode) => ThumbResult::Failed {
                id: job.id,
                bucket: job.bucket,
            },
        };
        shared.results.lock().unwrap().push(result);
        if is_cloud {
            let mut queue = shared.queue.lock().unwrap();
            queue.cloud_in_flight = queue.cloud_in_flight.saturating_sub(1);
            shared.cv.notify_all();
        }
        shared.ctx.request_repaint();
    }
}

// ---------------------------------------------------------------------------
// Viewer images: one worker that always decodes the most recently requested photo.
// ---------------------------------------------------------------------------

struct ViewerShared {
    wanted: Mutex<Option<(u64, PathBuf)>>,
    cv: Condvar,
    results: Mutex<Vec<ViewerResult>>,
    shutdown: AtomicBool,
    ctx: egui::Context,
}

pub enum ViewerResult {
    Ready { id: u64, image: ColorImage },
    Failed { id: u64, message: String },
}

pub struct ViewerLoader {
    shared: Arc<ViewerShared>,
}

impl ViewerLoader {
    pub fn new(ctx: &egui::Context) -> Self {
        let shared = Arc::new(ViewerShared {
            wanted: Mutex::new(None),
            cv: Condvar::new(),
            results: Mutex::new(Vec::new()),
            shutdown: AtomicBool::new(false),
            ctx: ctx.clone(),
        });
        let state = shared.clone();
        let _ = std::thread::Builder::new()
            .name("bunnery-viewer".to_string())
            .spawn(move || viewer_loop(state));
        Self { shared }
    }

    pub fn request(&self, id: u64, path: PathBuf) {
        *self.shared.wanted.lock().unwrap() = Some((id, path));
        self.shared.cv.notify_one();
    }

    pub fn take_results(&self) -> Vec<ViewerResult> {
        std::mem::take(&mut *self.shared.results.lock().unwrap())
    }
}

impl Drop for ViewerLoader {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Relaxed);
        self.shared.cv.notify_all();
    }
}

fn viewer_loop(shared: Arc<ViewerShared>) {
    loop {
        let job = {
            let mut wanted = shared.wanted.lock().unwrap();
            loop {
                if shared.shutdown.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(job) = wanted.take() {
                    break job;
                }
                wanted = shared.cv.wait(wanted).unwrap();
            }
        };

        // Lazy cloud loading: download an online-only photo now that the user
        // wants to see it. Reading the file triggers the sync provider.
        let decoded: Result<ColorImage, (String, String)> = (|| {
            if crate::cloud::is_online_only(&job.1)
                && let Err(e) = crate::cloud::hydrate(&job.1)
            {
                let message = crate::cloud::download_error_message(&job.1);
                return Err((e, message));
            }
            decode_image_scaled(&job.1, VIEWER_MAX_SIDE)
                .map(|image| to_color_image(&image))
                .map_err(|e| (e, "This image could not be opened.".to_string()))
        })();
        if let Err((e, _)) = &decoded {
            crate::logging::warn(format!("could not open {}: {e}", job.1.display()));
        }

        // Drop the result when the user has already moved to another photo.
        {
            let mut wanted = shared.wanted.lock().unwrap();
            match wanted.as_ref() {
                Some((id, _)) if *id == job.0 => {
                    // Still wanted; clear so it is not decoded a second time.
                    *wanted = None;
                }
                Some(_) => {
                    shared.ctx.request_repaint();
                    continue;
                }
                None => {}
            }
        }

        let result = match decoded {
            Ok(image) => ViewerResult::Ready { id: job.0, image },
            Err((_, message)) => ViewerResult::Failed { id: job.0, message },
        };
        shared.results.lock().unwrap().push(result);
        shared.ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: u64, bucket: u32) -> Job {
        Job {
            id,
            bucket,
            path: PathBuf::new(),
            modified: 0,
            size: 0,
        }
    }

    #[test]
    fn rejects_oversized_decoded_images() {
        assert!(check_decoded_size(MAX_DECODE_SIDE + 1, 1, 4).is_err());
        assert!(check_decoded_size(1, MAX_DECODE_SIDE + 1, 4).is_err());
        assert!(check_decoded_size(1, 1, MAX_DECODE_BYTES + 1).is_err());
        assert!(check_decoded_size(1, 1, 4).is_ok());
    }

    #[test]
    fn local_queue_drops_jobs_not_in_view() {
        let mut queue = Queue {
            local_jobs: VecDeque::from(vec![job(1, 384), job(2, 384), job(3, 256)]),
            cloud_jobs: VecDeque::new(),
            waiting: HashSet::from([(1, 384), (2, 384), (3, 256)]),
            wanted_cloud: HashSet::new(),
            wanted_local: HashSet::from([(1, 384), (3, 256)]),
            cloud_in_flight: 0,
            shutdown: false,
        };
        prune_local_jobs(&mut queue);
        let kept: Vec<(u64, u32)> = queue
            .local_jobs
            .iter()
            .map(|job| (job.id, job.bucket))
            .collect();
        assert_eq!(kept, vec![(1, 384), (3, 256)]);
        assert!(queue.waiting.contains(&(1, 384)));
        assert!(!queue.waiting.contains(&(2, 384)));
        assert!(queue.waiting.contains(&(3, 256)));
    }
}

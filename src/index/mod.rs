pub mod scan;
pub mod store;
#[cfg(windows)]
pub mod windows_search;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};

use crate::model::Photo;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexSource {
    /// Photos came from the Windows Search index (the system index behind Explorer).
    WindowsSearch,
    /// Photos came from Bunnery's own folder scan.
    LocalScan,
}

impl IndexSource {
    pub fn label(self) -> &'static str {
        match self {
            IndexSource::WindowsSearch => "Windows Search index",
            IndexSource::LocalScan => "Bunnery index",
        }
    }
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum IndexEvent {
    Progress {
        found: usize,
    },
    Finished {
        photos: Vec<Photo>,
        videos: Vec<Photo>,
        source: IndexSource,
        /// iCloud Photos favorites, read from iCloud's local database.
        icloud_favorites: HashSet<String>,
        /// Items with GPS coordinates, from EXIF and iCloud Photos.
        locations: HashMap<String, crate::location::GeoPoint>,
        /// Location database generation this result was written to.
        locations_generation: u64,
        /// True when photo or video files were added, changed or removed.
        data_changed: bool,
        /// Exact cloud/local duplicate groups.
        duplicates: crate::duplicates::DuplicateIndex,
    },
}

enum FavoritesState {
    Loading,
    Ready(HashSet<String>),
    Taken,
}

/// iCloud favorites loaded by the app at startup. The first index refresh
/// waits for this result instead of reading the iCloud database again; later
/// refreshes load favorites in parallel with rating reads.
pub struct SharedFavorites {
    state: Mutex<FavoritesState>,
    cv: Condvar,
}

impl SharedFavorites {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(FavoritesState::Loading),
            cv: Condvar::new(),
        }
    }

    pub fn set(&self, favorites: HashSet<String>) {
        {
            let mut state = self.state.lock().unwrap();
            if matches!(&*state, FavoritesState::Loading) {
                *state = FavoritesState::Ready(favorites);
            }
        }
        self.cv.notify_all();
    }

    pub fn take(&self) -> Option<HashSet<String>> {
        let mut state = self.state.lock().unwrap();
        loop {
            if matches!(&*state, FavoritesState::Loading) {
                state = self.cv.wait(state).unwrap();
                continue;
            }
            if matches!(&*state, FavoritesState::Taken) {
                return None;
            }
            if let FavoritesState::Ready(favorites) =
                std::mem::replace(&mut *state, FavoritesState::Taken)
            {
                return Some(favorites);
            }
        }
    }
}

/// Sort newest first, with a stable tie-break on the file name.
pub fn sort_photos(photos: &mut [Photo]) {
    photos.sort_by(|a, b| {
        let time = b.timeline_time().cmp(&a.timeline_time());
        if time != std::cmp::Ordering::Equal {
            return time;
        }
        let a_name = a
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let b_name = b
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        a_name
            .chars()
            .flat_map(char::to_lowercase)
            .cmp(b_name.chars().flat_map(char::to_lowercase))
    });
}

/// Build or refresh the index. Runs on a background thread.
///
/// When a cached index exists, a fast folder walk reuses its metadata and only
/// opens new or edited files. The database is not rewritten when every file
/// still matches. A full Windows Search query is kept for the first run, when
/// there is no cached metadata yet. If the Windows Search service is not
/// available, the folder scan is used instead.
pub fn build_index(
    store: &store::Store,
    roots: &[PathBuf],
    imported: &[PathBuf],
    location_store: &crate::location::LocationStore,
    shared_favorites: Arc<SharedFavorites>,
    cancel: &AtomicBool,
    tx: &Sender<IndexEvent>,
) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }

    let cached_photos = store.load_all();
    let cached_videos = store.load_videos();
    if !cached_photos.is_empty() || !cached_videos.is_empty() {
        refresh_local(
            store,
            roots,
            imported,
            location_store,
            &shared_favorites,
            cancel,
            tx,
            cached_photos,
            cached_videos,
            None,
        );
        return;
    }

    #[cfg(windows)]
    let prefetched_locations: Option<HashMap<String, crate::location::GeoPoint>>;

    #[cfg(windows)]
    {
        // Run the video query, the XCF folder walk and the iCloud location read
        // at the same time as the photo query.
        let (photos_result, videos_result, xcf_paths, icloud_locations) =
            std::thread::scope(|scope| {
                let locations_handle = scope.spawn(crate::icloud::load_locations);
                let xcf_handle = scope.spawn(|| scan::scan_xcf_local(roots, cancel));
                let videos_handle =
                    scope.spawn(|| windows_search::search_video_roots(roots, cancel, &|_| {}));
                let photos_result = windows_search::search_roots(roots, cancel, &|found| {
                    let _ = tx.send(IndexEvent::Progress { found });
                });
                let videos_result = videos_handle
                    .join()
                    .unwrap_or_else(|_| Err("video query thread stopped".to_string()));
                let xcf_paths = xcf_handle.join().unwrap_or_default();
                let locations = locations_handle.join().unwrap_or_default();
                (photos_result, videos_result, xcf_paths, locations)
            });
        let mut icloud_locations = Some(icloud_locations);
        match photos_result {
            Ok(mut photos) if !photos.is_empty() => {
                let mut videos = match videos_result {
                    Ok(videos) => videos,
                    Err(e) => {
                        crate::logging::warn(format!("Windows Search video query failed: {e}"));
                        Vec::new()
                    }
                };
                // Imported files and GIMP files are read from disk directly.
                // Only their cached metadata is loaded, not the whole list.
                if !imported.is_empty() || !xcf_paths.is_empty() {
                    let mut wanted: Vec<PathBuf> =
                        Vec::with_capacity(imported.len() + xcf_paths.len());
                    wanted.extend(imported.iter().cloned());
                    wanted.extend(xcf_paths.iter().cloned());
                    let cached_map = store.cached_photos_for_paths(&wanted);
                    if !imported.is_empty() {
                        let (local_photos, local_videos) = scan::scan_paths(imported, &cached_map);
                        let added = local_photos.len() + local_videos.len();
                        merge_extra(&mut photos, local_photos);
                        merge_extra(&mut videos, local_videos);
                        crate::logging::info(format!(
                            "index: read {added} of {} imported file(s) from disk",
                            imported.len()
                        ));
                    }
                    if !xcf_paths.is_empty() {
                        let (xcf_photos, _) = scan::scan_paths(&xcf_paths, &cached_map);
                        crate::logging::info(format!(
                            "index: read {} GIMP XCF file(s) from disk",
                            xcf_photos.len()
                        ));
                        merge_extra(&mut photos, xcf_photos);
                    }
                }
                // Windows Search does not cover many external drives and network
                // shares. Read added library folders from disk and merge them.
                let default_roots = crate::util::picture_roots();
                let extra_roots: Vec<PathBuf> = roots
                    .iter()
                    .filter(|root| {
                        !default_roots
                            .iter()
                            .any(|d| crate::util::path_key(d) == crate::util::path_key(root))
                    })
                    .cloned()
                    .collect();
                if !extra_roots.is_empty() {
                    let cached_photo_map: HashMap<String, Photo> = store
                        .load_all()
                        .into_iter()
                        .map(|photo| (photo.key(), photo))
                        .collect();
                    let cached_video_map: HashMap<String, Photo> = store
                        .load_videos()
                        .into_iter()
                        .map(|video| (video.key(), video))
                        .collect();
                    let extra = scan::scan_local_all(
                        &extra_roots,
                        &cached_photo_map,
                        &cached_video_map,
                        cancel,
                        &mut |_| {},
                    );
                    crate::logging::info(format!(
                        "index: scanned {} library folder(s) from disk: {} photos, {} videos",
                        extra_roots.len(),
                        extra.photos.len(),
                        extra.videos.len()
                    ));
                    merge_extra(&mut photos, extra.photos);
                    merge_extra(&mut videos, extra.videos);
                }
                sort_photos(&mut photos);
                sort_photos(&mut videos);
                let photos_changed = !same_photo_list(&cached_photos, &photos);
                let videos_changed = !same_photo_list(&cached_videos, &videos);
                if photos_changed && let Err(e) = store.replace_all(&photos) {
                    crate::logging::warn(format!("could not save the index: {e}"));
                }
                if videos_changed && let Err(e) = store.replace_videos(&videos) {
                    crate::logging::warn(format!("could not save the video list: {e}"));
                }
                crate::logging::info(format!("index ready: {} videos", videos.len()));
                let empty_changed = HashSet::new();
                let changed_for_ratings = if photos_changed {
                    None
                } else {
                    Some(&empty_changed)
                };
                finish_index(
                    store,
                    location_store,
                    &shared_favorites,
                    cancel,
                    tx,
                    photos,
                    videos,
                    IndexSource::WindowsSearch,
                    changed_for_ratings,
                    None,
                    photos_changed || videos_changed,
                    IcloudLocations::Ready(icloud_locations.take().unwrap_or_default()),
                );
                return;
            }
            Ok(_) => {
                crate::logging::info("Windows Search returned no photos; using the local scan")
            }
            Err(e) => crate::logging::info(format!(
                "Windows Search is not available ({e}); using the local scan"
            )),
        }
        prefetched_locations = icloud_locations;
    }
    #[cfg(not(windows))]
    let prefetched_locations: Option<HashMap<String, crate::location::GeoPoint>> = None;
    let _ = &prefetched_locations;

    if cancel.load(Ordering::Relaxed) {
        return;
    }
    refresh_local(
        store,
        roots,
        imported,
        location_store,
        &shared_favorites,
        cancel,
        tx,
        cached_photos,
        cached_videos,
        prefetched_locations,
    );
}

/// Refresh the photo and video lists from the folders, reusing cached metadata
/// for unchanged files. The iCloud location read runs at the same time when it
/// was not already started by the first-run Windows Search path.
#[allow(clippy::too_many_arguments)]
fn refresh_local(
    store: &store::Store,
    roots: &[PathBuf],
    imported: &[PathBuf],
    location_store: &crate::location::LocationStore,
    shared_favorites: &Arc<SharedFavorites>,
    cancel: &AtomicBool,
    tx: &Sender<IndexEvent>,
    cached_photos: Vec<Photo>,
    cached_videos: Vec<Photo>,
    prefetched_locations: Option<HashMap<String, crate::location::GeoPoint>>,
) {
    let map_started = std::time::Instant::now();
    let cached_photo_map: HashMap<String, Photo> = cached_photos
        .into_iter()
        .map(|photo| {
            let key = photo.key();
            (key, photo)
        })
        .collect();
    let cached_video_map: HashMap<String, Photo> = cached_videos
        .into_iter()
        .map(|video| {
            let key = video.key();
            (key, video)
        })
        .collect();
    let map_ms = map_started.elapsed().as_millis();
    // Read iCloud locations in the background; the scan and ratings do not wait
    // for it. Its result is joined only when locations are merged at the end.
    let locations_thread = if prefetched_locations.is_none() {
        Some(std::thread::spawn(crate::icloud::load_locations))
    } else {
        None
    };
    let scan_started = std::time::Instant::now();
    let result = scan::scan_local_all(
        roots,
        &cached_photo_map,
        &cached_video_map,
        cancel,
        &mut |found| {
            let _ = tx.send(IndexEvent::Progress { found });
        },
    );
    let scan_ms = scan_started.elapsed().as_millis();
    let mut photos = result.photos;
    let mut videos = result.videos;
    let mut photos_changed = result.photos_changed;
    let mut videos_changed = result.videos_changed;
    let mut changed_photos = result.changed_photos;
    let online_photos = result.online_photos;
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    if !imported.is_empty() {
        let (local_photos, local_videos) = scan::scan_paths(imported, &cached_photo_map);
        let added = local_photos.len() + local_videos.len();
        if !local_photos.is_empty() {
            photos_changed = true;
            for photo in &local_photos {
                changed_photos.insert(photo.key());
            }
        }
        if !local_videos.is_empty() {
            videos_changed = true;
        }
        merge_extra(&mut photos, local_photos);
        merge_extra(&mut videos, local_videos);
        crate::logging::info(format!(
            "index: read {added} of {} imported file(s) from disk",
            imported.len()
        ));
    }
    drop(cached_photo_map);
    drop(cached_video_map);
    let sort_started = std::time::Instant::now();
    sort_photos(&mut photos);
    sort_photos(&mut videos);
    let sort_ms = sort_started.elapsed().as_millis();
    let save_started = std::time::Instant::now();
    if photos_changed && let Err(e) = store.replace_all(&photos) {
        crate::logging::warn(format!("could not save the index: {e}"));
    }
    if videos_changed && let Err(e) = store.replace_videos(&videos) {
        crate::logging::warn(format!("could not save the video list: {e}"));
    }
    let save_ms = save_started.elapsed().as_millis();
    crate::logging::info(format!(
        "local scan: {} photos, {} videos in {} ms (cache map {} ms, scan {} ms, sort {} ms, save {} ms; changed photos={} videos={})",
        photos.len(),
        videos.len(),
        map_ms + scan_ms + sort_ms + save_ms,
        map_ms,
        scan_ms,
        sort_ms,
        save_ms,
        photos_changed,
        videos_changed
    ));
    crate::logging::info(format!("index ready: {} videos", videos.len()));
    let icloud_locations = match prefetched_locations {
        Some(map) => IcloudLocations::Ready(map),
        None => match locations_thread {
            Some(handle) => IcloudLocations::Loading(handle),
            None => IcloudLocations::Ready(HashMap::new()),
        },
    };
    finish_index(
        store,
        location_store,
        shared_favorites,
        cancel,
        tx,
        photos,
        videos,
        IndexSource::LocalScan,
        Some(&changed_photos),
        Some(&online_photos),
        photos_changed || videos_changed,
        icloud_locations,
    );
}

enum IcloudLocations {
    Ready(HashMap<String, crate::location::GeoPoint>),
    Loading(std::thread::JoinHandle<HashMap<String, crate::location::GeoPoint>>),
}

/// Save settings, refresh ratings, favorites and locations, then send the
/// finished index. Ratings, favorites and pending iCloud locations run in
/// parallel.
#[allow(clippy::too_many_arguments)]
fn finish_index(
    store: &store::Store,
    location_store: &crate::location::LocationStore,
    shared_favorites: &Arc<SharedFavorites>,
    cancel: &AtomicBool,
    tx: &Sender<IndexEvent>,
    photos: Vec<Photo>,
    videos: Vec<Photo>,
    source: IndexSource,
    changed_photos: Option<&HashSet<String>>,
    online_photos: Option<&HashSet<String>>,
    data_changed: bool,
    icloud_locations: IcloudLocations,
) {
    store.set_meta(
        "last_source",
        match source {
            IndexSource::WindowsSearch => "windows_search",
            IndexSource::LocalScan => "local_scan",
        },
    );
    let icloud_favorites = std::thread::scope(|scope| {
        let favorites_handle = scope.spawn(|| {
            shared_favorites
                .take()
                .unwrap_or_else(crate::icloud::load_favorites)
        });
        sync_local_ratings(store, &photos, changed_photos, cancel);
        favorites_handle.join().unwrap_or_default()
    });
    let icloud_locations = match icloud_locations {
        IcloudLocations::Ready(map) => map,
        IcloudLocations::Loading(handle) => handle.join().unwrap_or_default(),
    };
    let (locations, locations_generation) = crate::location::sync_locations(
        location_store,
        &photos,
        &videos,
        &icloud_locations,
        online_photos,
        cancel,
    );
    let icloud_hashes = crate::icloud::load_hashes();
    let duplicates =
        crate::duplicates::find_duplicates(&photos, &videos, &icloud_hashes, store, cancel);
    let _ = tx.send(IndexEvent::Finished {
        photos,
        videos,
        source,
        icloud_favorites,
        locations,
        locations_generation,
        data_changed,
        duplicates,
    });
}

/// True when both lists hold the same files with the same metadata.
fn same_photo_list(cached: &[Photo], current: &[Photo]) -> bool {
    if cached.len() != current.len() {
        return false;
    }
    let mut old: HashMap<u64, &Photo> = cached.iter().map(|photo| (photo.id(), photo)).collect();
    current.iter().all(|photo| {
        old.remove(&photo.id()).is_some_and(|prev| {
            prev.path == photo.path
                && prev.date_taken == photo.date_taken
                && prev.date_modified == photo.date_modified
                && prev.size == photo.size
                && prev.width == photo.width
                && prev.height == photo.height
        })
    })
}

/// Replace entries that share a path with the locally read copies, and add the
/// new ones. This keeps imported files in the list even when Windows Search has
/// not indexed them yet, and never adds a duplicate.
fn merge_extra(target: &mut Vec<Photo>, extra: Vec<Photo>) {
    if extra.is_empty() {
        return;
    }
    let ids: HashSet<u64> = extra.iter().map(Photo::id).collect();
    target.retain(|p| !ids.contains(&p.id()));
    target.extend(extra);
}

/// Read EXIF ratings for local JPEG/TIFF photos and cache them in the local
/// database. Cloud ratings and ratings for other formats stay as they are.
/// Only files in `changed_photos` need their EXIF rating read again. `None`
/// means the whole cached list was rebuilt, so every local photo is checked.
fn sync_local_ratings(
    store: &store::Store,
    photos: &[Photo],
    changed_photos: Option<&HashSet<String>>,
    cancel: &AtomicBool,
) {
    if changed_photos.is_some_and(|keys| keys.is_empty()) {
        crate::logging::info("ratings: no changed photo files; skipped EXIF rating read");
        return;
    }
    let started = std::time::Instant::now();
    let load_started = std::time::Instant::now();
    let baseline = store.load_ratings();
    let load_ms = load_started.elapsed().as_millis();
    let filter_started = std::time::Instant::now();
    let targets: Vec<&Photo> = photos
        .iter()
        .filter(|photo| {
            if let Some(keys) = changed_photos
                && !keys.contains(&photo.key())
            {
                return false;
            }
            crate::cloud::provider_for(&photo.path).is_none()
                && crate::rating::supports_exif(&photo.path)
        })
        .collect();
    let filter_ms = filter_started.elapsed().as_millis();
    if targets.is_empty() {
        return;
    }
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 8);
    let chunk_size = targets.len().div_ceil(threads);
    let read_started = std::time::Instant::now();
    let (found, key_ns, read_ns) = std::thread::scope(|scope| {
        let handles: Vec<_> = targets
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    let mut out = Vec::with_capacity(chunk.len());
                    let mut key_ns = 0u128;
                    let mut read_ns = 0u128;
                    for photo in chunk {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let key_started = std::time::Instant::now();
                        let key = photo.key();
                        key_ns += key_started.elapsed().as_nanos();
                        let read_started = std::time::Instant::now();
                        let rating = crate::rating::read_rating(&photo.path);
                        read_ns += read_started.elapsed().as_nanos();
                        out.push((key, rating));
                    }
                    (out, key_ns, read_ns)
                })
            })
            .collect();
        let mut all = Vec::with_capacity(targets.len());
        let mut key_ns = 0u128;
        let mut read_ns = 0u128;
        for handle in handles {
            if let Ok((part, keys, reads)) = handle.join() {
                all.extend(part);
                key_ns += keys;
                read_ns += reads;
            }
        }
        (all, key_ns, read_ns)
    });
    let read_ms = read_started.elapsed().as_millis();
    let save_started = std::time::Instant::now();
    if let Err(e) = store.apply_exif_ratings(&baseline, &found) {
        crate::logging::warn(format!("could not save ratings: {e}"));
    }
    crate::logging::info(format!(
        "read EXIF ratings from {} local photos in {} ms (load {load_ms} ms, filter {filter_ms} ms, wall {read_ms} ms, keys {} ms, file reads {} ms, save {} ms)",
        targets.len(),
        started.elapsed().as_millis(),
        key_ns / 1_000_000,
        read_ns / 1_000_000,
        save_started.elapsed().as_millis()
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(path: &str, width: u32) -> Photo {
        Photo {
            path: PathBuf::from(path),
            date_taken: 0,
            date_modified: 1,
            size: 1,
            width,
            height: 1,
        }
    }

    #[test]
    fn merge_extra_adds_new_files_and_replaces_existing_without_duplicates() {
        let mut target = vec![
            photo("C:\\Pictures\\old.jpg", 10),
            photo("C:\\Pictures\\Imported\\new.jpg", 0),
        ];
        let extra = vec![
            photo("C:\\Pictures\\Imported\\new.jpg", 4),
            photo("C:\\Pictures\\Imported\\added.jpg", 5),
        ];
        merge_extra(&mut target, extra);
        assert_eq!(target.len(), 3);
        assert!(
            target
                .iter()
                .any(|p| p.path.ends_with("old.jpg") && p.width == 10)
        );
        let updated: Vec<_> = target
            .iter()
            .filter(|p| p.path.ends_with("new.jpg"))
            .collect();
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].width, 4);
        assert!(
            target
                .iter()
                .any(|p| p.path.ends_with("added.jpg") && p.width == 5)
        );
    }
}

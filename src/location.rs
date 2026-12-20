//! Photo locations: GPS coordinates from photo EXIF or from iCloud Photos'
//! database, cached in a separate SQLite database.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use rusqlite::{Connection, params};
use walkdir::WalkDir;

use crate::model::Photo;
use crate::util::{ensure_dir, path_key};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeoPoint {
    pub lat: f64,
    pub lon: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationSource {
    Exif,
    ICloud,
}

/// One row of the location cache: the file state it belongs to, plus the
/// coordinates when the item has a location. `point == None` caches the fact
/// that the item was checked and has no location.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CachedLocation {
    pub modified: i64,
    pub size: u64,
    pub point: Option<GeoPoint>,
    pub source: LocationSource,
}

/// Separate SQLite database for locations (`locations.db`).
/// All clones share one lock for writes and one generation number. The
/// generation changes whenever the database is cleared, so an old refresh or
/// scan result can be told apart from newer data.
#[derive(Clone)]
pub struct LocationStore {
    path: PathBuf,
    lock: Arc<Mutex<()>>,
    generation: Arc<AtomicU64>,
    reset_pending: Arc<AtomicBool>,
}

impl LocationStore {
    pub fn new(path: PathBuf) -> Self {
        if let Some(parent) = path.parent() {
            ensure_dir(parent);
        }
        let store = Self {
            path,
            lock: Arc::new(Mutex::new(())),
            generation: Arc::new(AtomicU64::new(0)),
            reset_pending: Arc::new(AtomicBool::new(false)),
        };
        if let Ok(conn) = store.open() {
            // Set WAL and the schema once, not on every query.
            let _: rusqlite::Result<String> =
                conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0));
            let _ = conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS locations (
                    key TEXT PRIMARY KEY,
                    modified INTEGER NOT NULL,
                    size INTEGER NOT NULL,
                    data BLOB NOT NULL
                );",
            );
        }
        store
    }

    fn open(&self) -> rusqlite::Result<Connection> {
        let conn = Connection::open(&self.path)?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(2500));
        let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        Ok(conn)
    }

    pub fn load_all(&self) -> HashMap<String, CachedLocation> {
        let mut entries = HashMap::new();
        let mut decomp = flate2::Decompress::new(false);
        let mut scratch = Vec::with_capacity(64);
        let result = (|| -> rusqlite::Result<()> {
            let conn = self.open()?;
            let mut stmt = conn.prepare("SELECT key, modified, size, data FROM locations")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                let modified: i64 = row.get(1)?;
                let size: i64 = row.get(2)?;
                if let rusqlite::types::ValueRef::Blob(blob) = row.get_ref(3)?
                    && let Some((point, source)) = decode_payload(&mut decomp, &mut scratch, blob)
                {
                    entries.insert(
                        key,
                        CachedLocation {
                            modified,
                            size: size.max(0) as u64,
                            point,
                            source,
                        },
                    );
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::logging::warn(format!("could not read the location cache: {e}"));
        }
        entries
    }

    fn lock_guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Current database generation. It changes when the database is cleared.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Mark that a reset was requested. While a reset is pending, an index
    /// refresh that starts must not write its old snapshot to the database.
    pub fn begin_reset(&self) {
        self.reset_pending.store(true, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    pub fn reset_pending(&self) -> bool {
        self.reset_pending.load(Ordering::SeqCst)
    }

    /// Locked write helper for tests.
    #[cfg(test)]
    pub fn apply(
        &self,
        upserts: &[(String, CachedLocation)],
        deletes: &[String],
    ) -> rusqlite::Result<()> {
        let _guard = self.lock_guard();
        self.apply_raw(upserts, deletes)
    }

    /// Write rows while the caller already holds the write lock.
    fn apply_raw(
        &self,
        upserts: &[(String, CachedLocation)],
        deletes: &[String],
    ) -> rusqlite::Result<()> {
        let mut conn = self.open()?;
        let tx = conn.transaction()?;
        {
            let mut insert = tx.prepare(
                "INSERT OR REPLACE INTO locations (key, modified, size, data)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (key, entry) in upserts {
                insert.execute(params![
                    key,
                    entry.modified,
                    entry.size as i64,
                    encode_payload(entry)
                ])?;
            }
            let mut delete = tx.prepare("DELETE FROM locations WHERE key = ?1")?;
            for key in deletes {
                delete.execute(params![key])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Delete every cached location record and start a new generation.
    #[cfg(test)]
    pub fn clear(&self) -> rusqlite::Result<()> {
        let _guard = self.lock_guard();
        self.clear_raw()?;
        self.generation.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Delete rows while the caller already holds the write lock.
    fn clear_raw(&self) -> rusqlite::Result<()> {
        let conn = self.open()?;
        conn.execute("DELETE FROM locations", [])?;
        Ok(())
    }

    /// Only the items that have coordinates. Streams rows so the full cache
    /// does not need to sit in memory at once.
    pub fn points(&self) -> HashMap<String, GeoPoint> {
        let mut points = HashMap::new();
        let mut decomp = flate2::Decompress::new(false);
        let mut scratch = Vec::with_capacity(64);
        let result = (|| -> rusqlite::Result<()> {
            let conn = self.open()?;
            let mut stmt = conn.prepare("SELECT key, data FROM locations")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                if let rusqlite::types::ValueRef::Blob(blob) = row.get_ref(1)?
                    && let Some((Some(point), _)) = decode_payload(&mut decomp, &mut scratch, blob)
                {
                    points.insert(key, point);
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::logging::warn(format!("could not read the location cache: {e}"));
        }
        points
    }
}

fn encode_payload(entry: &CachedLocation) -> Vec<u8> {
    // A location record is only 19 bytes, so store it without compression.
    // Compressed empty records were 5 bytes but cost an inflate call on every
    // cache read, which added up over the whole library.
    let mut raw = Vec::with_capacity(19);
    raw.push(1u8);
    raw.push(match entry.source {
        LocationSource::Exif => 0u8,
        LocationSource::ICloud => 1u8,
    });
    match entry.point {
        Some(point) => {
            raw.push(1);
            raw.extend_from_slice(&point.lat.to_le_bytes());
            raw.extend_from_slice(&point.lon.to_le_bytes());
        }
        None => {
            raw.push(0);
            raw.extend_from_slice(&0f64.to_le_bytes());
            raw.extend_from_slice(&0f64.to_le_bytes());
        }
    }
    raw
}

/// Decode a new raw record or an older deflate-compressed one. Legacy records
/// are always a single 19-byte payload, so the inflater output is capped.
fn decode_payload(
    _decomp: &mut flate2::Decompress,
    _scratch: &mut Vec<u8>,
    data: &[u8],
) -> Option<(Option<GeoPoint>, LocationSource)> {
    use std::io::Read;
    let mut legacy = Vec::new();
    let raw: &[u8] = if data.len() == 19 && data[0] == 1 {
        data
    } else {
        let decoder = flate2::read::DeflateDecoder::new(data);
        decoder.take(65).read_to_end(&mut legacy).ok()?;
        if legacy.len() > 64 {
            return None;
        }
        legacy.as_slice()
    };
    if raw.len() < 19 || raw[0] != 1 {
        return None;
    }
    let source = match raw[1] {
        1 => LocationSource::ICloud,
        _ => LocationSource::Exif,
    };
    if raw[2] == 0 {
        return Some((None, source));
    }
    let lat = f64::from_le_bytes(raw[3..11].try_into().ok()?);
    let lon = f64::from_le_bytes(raw[11..19].try_into().ok()?);
    Some((Some(GeoPoint { lat, lon }), source))
}

/// Apply GPS reference letters (N/S/E/W) to unsigned degree values.
pub fn make_geo(lat_abs: f64, lon_abs: f64, lat_ref: &str, lon_ref: &str) -> Option<GeoPoint> {
    if !lat_abs.is_finite() || !lon_abs.is_finite() {
        return None;
    }
    let lat_letter = lat_ref
        .trim()
        .chars()
        .next()
        .map(|c| c.to_ascii_uppercase());
    let lon_letter = lon_ref
        .trim()
        .chars()
        .next()
        .map(|c| c.to_ascii_uppercase());
    let mut lat = lat_abs.abs();
    let mut lon = lon_abs.abs();
    if lat_letter == Some('S') {
        lat = -lat;
    }
    if lon_letter == Some('W') {
        lon = -lon;
    }
    if lat.abs() > 90.0 || lon.abs() > 180.0 || (lat == 0.0 && lon == 0.0) {
        return None;
    }
    Some(GeoPoint { lat, lon })
}

fn exif_capable(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("jpg" | "jpeg" | "jfif" | "tif" | "tiff" | "heic" | "heif")
    )
}

fn gps_coord(exif: &exif::Exif, tag: exif::Tag) -> Option<f64> {
    let field = exif.get_field(tag, exif::In::PRIMARY)?;
    let exif::Value::Rational(values) = &field.value else {
        return None;
    };
    if values.len() < 3 {
        return None;
    }
    let degrees = values[0].to_f64();
    let minutes = values[1].to_f64();
    let seconds = values[2].to_f64();
    let value = degrees + minutes / 60.0 + seconds / 3600.0;
    value.is_finite().then_some(value)
}

fn gps_ref(exif: &exif::Exif, tag: exif::Tag) -> String {
    let Some(field) = exif.get_field(tag, exif::In::PRIMARY) else {
        return String::new();
    };
    match &field.value {
        exif::Value::Ascii(values) => values
            .first()
            .map(|bytes| {
                String::from_utf8_lossy(bytes)
                    .trim_matches('\0')
                    .trim()
                    .to_string()
            })
            .unwrap_or_default(),
        _ => field
            .display_value()
            .to_string()
            .trim_matches('"')
            .to_string(),
    }
}

/// Read GPS coordinates from a local file's EXIF data.
pub fn read_exif_location(path: &Path) -> Option<GeoPoint> {
    if !exif_capable(path) {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let exif = exif::Reader::new().read_from_container(&mut reader).ok()?;
    let lat = gps_coord(&exif, exif::Tag::GPSLatitude)?;
    let lon = gps_coord(&exif, exif::Tag::GPSLongitude)?;
    let lat_ref = gps_ref(&exif, exif::Tag::GPSLatitudeRef);
    let lon_ref = gps_ref(&exif, exif::Tag::GPSLongitudeRef);
    make_geo(lat, lon, &lat_ref, &lon_ref)
}

/// One file to check for location data: (key, path, modified, size).
pub type LocationFile = (String, PathBuf, i64, u64);

/// Result of a background location scan, sent back to the app.
pub struct LocationScanDone {
    pub points: HashMap<String, GeoPoint>,
    pub scanned: usize,
    pub found: usize,
    /// Location database generation this result was written to.
    pub generation: u64,
    /// True when the scan replaced the database (a full regenerate).
    pub replaces: bool,
    pub error: Option<String>,
}

/// True when this file type can hold EXIF GPS data.
pub fn can_have_exif_location(path: &Path) -> bool {
    exif_capable(path)
}

/// Read EXIF GPS data for a list of files in parallel. Online-only cloud files
/// are skipped. Returns one cache entry per checked file, with or without a
/// location.
pub fn read_locations_for_files(
    files: &[LocationFile],
    cancel: &AtomicBool,
) -> Vec<(String, CachedLocation)> {
    let targets: Vec<LocationFile> = files
        .iter()
        .filter(|(_, path, _, _)| exif_capable(path) && !crate::cloud::is_online_only(path))
        .cloned()
        .collect();
    if targets.is_empty() {
        return Vec::new();
    }
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 8)
        .min(targets.len());
    let chunk_size = targets.len().div_ceil(threads);
    std::thread::scope(|scope| {
        let handles: Vec<_> = targets
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    let mut out = Vec::with_capacity(chunk.len());
                    for (key, path, modified, size) in chunk {
                        if cancel.load(Ordering::Relaxed) {
                            break;
                        }
                        let point = read_exif_location(path);
                        out.push((
                            key.clone(),
                            CachedLocation {
                                modified: *modified,
                                size: *size,
                                point,
                                source: LocationSource::Exif,
                            },
                        ));
                    }
                    out
                })
            })
            .collect();
        let mut all = Vec::with_capacity(targets.len());
        for handle in handles {
            if let Ok(part) = handle.join() {
                all.extend(part);
            }
        }
        all
    })
}

/// The located points from a set of cache entries.
pub fn points_from_entries(entries: &[(String, CachedLocation)]) -> HashMap<String, GeoPoint> {
    let mut points = HashMap::new();
    for (key, entry) in entries {
        if let Some(point) = entry.point {
            points.insert(key.clone(), point);
        }
    }
    points
}

/// Walk library folders and read EXIF GPS data for supported image files.
/// Returns the number of files found and the cache entries for them.
pub fn scan_folders_for_locations(
    roots: &[PathBuf],
    cancel: &AtomicBool,
) -> (usize, Vec<(String, CachedLocation)>) {
    let mut files: Vec<LocationFile> = Vec::new();
    for root in roots {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        if !root.is_dir() {
            continue;
        }
        let walker = WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                if entry.depth() == 0 || !entry.file_type().is_dir() {
                    return true;
                }
                let name = entry.file_name().to_string_lossy();
                if name.starts_with('.') {
                    return false;
                }
                !(name.eq_ignore_ascii_case("$RECYCLE.BIN")
                    || name.eq_ignore_ascii_case("System Volume Information"))
            });
        for entry in walker.flatten() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if !exif_capable(path) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            files.push((path_key(path), path.to_path_buf(), modified, meta.len()));
        }
    }
    let checked = files.len();
    let entries = read_locations_for_files(&files, cancel);
    (checked, entries)
}

/// Clear the location database and read EXIF locations for the given files as
/// one locked step. A refresh cannot write between the clear and the scan.
pub fn regenerate_locations(
    store: &LocationStore,
    files: &[LocationFile],
    cancel: &AtomicBool,
) -> LocationScanDone {
    let _guard = store.lock_guard();
    let clear_error = store.clear_raw().err();
    store.generation.fetch_add(1, Ordering::SeqCst);
    let generation = store.generation();
    store.reset_pending.store(false, Ordering::SeqCst);
    if let Some(e) = clear_error {
        return LocationScanDone {
            points: HashMap::new(),
            scanned: 0,
            found: 0,
            generation,
            replaces: true,
            error: Some(format!("Could not clear the location database: {e}")),
        };
    }
    let entries = read_locations_for_files(files, cancel);
    let scanned = entries.len();
    let points = points_from_entries(&entries);
    let found = points.len();
    let upserts: Vec<(String, CachedLocation)> = entries
        .iter()
        .filter(|(_, entry)| entry.point.is_some())
        .cloned()
        .collect();
    let error = if upserts.is_empty() {
        None
    } else {
        store
            .apply_raw(&upserts, &[])
            .err()
            .map(|e| format!("Could not save locations: {e}"))
    };
    LocationScanDone {
        points,
        scanned,
        found,
        generation,
        replaces: true,
        error,
    }
}

/// Walk library folders and save found EXIF locations as one locked step.
pub fn scan_libraries_and_apply(
    store: &LocationStore,
    roots: &[PathBuf],
    cancel: &AtomicBool,
) -> LocationScanDone {
    let _guard = store.lock_guard();
    let generation = store.generation();
    let (checked, entries) = scan_folders_for_locations(roots, cancel);
    let points = points_from_entries(&entries);
    let found = points.len();
    let upserts: Vec<(String, CachedLocation)> = entries
        .iter()
        .filter(|(_, entry)| entry.point.is_some())
        .cloned()
        .collect();
    let error = if upserts.is_empty() {
        None
    } else {
        store
            .apply_raw(&upserts, &[])
            .err()
            .map(|e| format!("Could not save locations: {e}"))
    };
    LocationScanDone {
        points,
        scanned: checked,
        found,
        generation,
        replaces: false,
        error,
    }
}

/// Apply a finished location scan or reset result to the points shown by the
/// app. The app clears its points when a reset starts, so a reset result only
/// replaces an empty map. Reset and scan results can arrive in either order;
/// merging keeps the points that a scan saved after the reset.
pub fn apply_location_points(
    locations: &mut HashMap<String, GeoPoint>,
    replaces: bool,
    points: HashMap<String, GeoPoint>,
) {
    if replaces && locations.is_empty() {
        *locations = points;
    } else {
        for (key, point) in points {
            locations.insert(key, point);
        }
    }
}

/// Combine iCloud Photos locations, cached results, and new EXIF reads for the
/// current photo and video list. Saves changed rows to the location database
/// and returns the items that have coordinates and the database generation
/// the write belongs to.
pub fn sync_locations(
    store: &LocationStore,
    photos: &[Photo],
    videos: &[Photo],
    icloud: &HashMap<String, GeoPoint>,
    online_photos: Option<&std::collections::HashSet<String>>,
    cancel: &AtomicBool,
) -> (HashMap<String, GeoPoint>, u64) {
    // Hold the write lock for the whole read-snapshot and save step so a
    // location scan cannot change the database in between. The generation is
    // read at the start: a reset that happens meanwhile makes this result stale.
    let _guard = store.lock_guard();
    let generation = store.generation();
    if store.reset_pending() {
        crate::logging::info(
            "locations: skipped a refresh while the location database is being reset",
        );
        return (HashMap::new(), generation);
    }
    let started = Instant::now();
    // Take entries out of `cached` as items are seen. What remains at the end
    // are stale rows to delete. This avoids a full copy of the cache and a
    // separate map of every current path, which was a large memory peak.
    let mut cached = store.load_all();
    let total = photos.len() + videos.len();
    let mut points: HashMap<String, GeoPoint> = HashMap::new();
    let mut updates: Vec<(String, CachedLocation)> = Vec::new();
    let mut deletes: Vec<String> = Vec::new();
    let mut to_read: Vec<(String, PathBuf, i64, u64)> = Vec::new();
    let mut cache_hits = 0usize;
    let mut from_exif = 0usize;
    let mut from_icloud = 0usize;

    for item in photos.iter().chain(videos.iter()) {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let key = item.key();
        let prev = cached.remove(&key);
        if let Some(&point) = icloud.get(&key) {
            from_icloud += 1;
            points.insert(key.clone(), point);
            let entry = CachedLocation {
                modified: item.date_modified,
                size: item.size,
                point: Some(point),
                source: LocationSource::ICloud,
            };
            if prev != Some(entry) {
                updates.push((key, entry));
            }
            continue;
        }
        if let Some(prev_entry) = prev
            && prev_entry.modified == item.date_modified
            && prev_entry.size == item.size
        {
            let stale_icloud =
                prev_entry.source == LocationSource::ICloud && !icloud.contains_key(&key);
            if !stale_icloud {
                cache_hits += 1;
                if let Some(point) = prev_entry.point {
                    points.insert(key, point);
                    match prev_entry.source {
                        LocationSource::ICloud => from_icloud += 1,
                        LocationSource::Exif => from_exif += 1,
                    }
                }
                continue;
            }
        }
        let is_video = crate::util::is_video_path(&item.path);
        let capable = !is_video && exif_capable(&item.path);
        let online = capable
            && match online_photos {
                Some(keys) => keys.contains(&key),
                None => crate::cloud::is_online_only(&item.path),
            };
        if capable && !online {
            to_read.push((key, item.path.clone(), item.date_modified, item.size));
        } else if capable && online {
            // Do not save a negative cache entry for an online-only file. After
            // download, its size and time can stay the same while EXIF is new.
            if prev.is_some() {
                deletes.push(key);
            }
        } else {
            let entry = CachedLocation {
                modified: item.date_modified,
                size: item.size,
                point: None,
                source: LocationSource::Exif,
            };
            if prev != Some(entry) {
                updates.push((key, entry));
            }
        }
    }

    let read_count = to_read.len();
    if !to_read.is_empty() && !cancel.load(Ordering::Relaxed) {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 8);
        let chunk_size = to_read.len().div_ceil(threads);
        let found: Vec<(String, i64, u64, Option<GeoPoint>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = to_read
                .chunks(chunk_size)
                .map(|chunk| {
                    scope.spawn(move || {
                        let mut out = Vec::with_capacity(chunk.len());
                        for (key, path, modified, size) in chunk {
                            if cancel.load(Ordering::Relaxed) {
                                break;
                            }
                            out.push((key.clone(), *modified, *size, read_exif_location(path)));
                        }
                        out
                    })
                })
                .collect();
            let mut all = Vec::with_capacity(to_read.len());
            for handle in handles {
                if let Ok(part) = handle.join() {
                    all.extend(part);
                }
            }
            all
        });
        for (key, modified, size, point) in found {
            if let Some(point) = point {
                from_exif += 1;
                points.insert(key.clone(), point);
            }
            updates.push((
                key,
                CachedLocation {
                    modified,
                    size,
                    point,
                    source: LocationSource::Exif,
                },
            ));
        }
    }

    if !cancel.load(Ordering::Relaxed) {
        deletes.extend(cached.into_keys());
        if (!updates.is_empty() || !deletes.is_empty())
            && let Err(e) = store.apply_raw(&updates, &deletes)
        {
            crate::logging::warn(format!("could not save the location cache: {e}"));
        }
    }
    crate::logging::info(format!(
        "locations: {} geotagged ({} EXIF, {} iCloud) from {} items in {} ms; {} cache hits, {} EXIF reads",
        points.len(),
        from_exif,
        from_icloud,
        total,
        started.elapsed().as_millis(),
        cache_hits,
        read_count
    ));
    (points, generation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gps_refs_set_signs_and_reject_bad_values() {
        let p = make_geo(42.5, 74.25, "N", "W").unwrap();
        assert!((p.lat - 42.5).abs() < 1e-9);
        assert!((p.lon + 74.25).abs() < 1e-9);
        let p = make_geo(33.9, 151.2, "S", "E").unwrap();
        assert!((p.lat + 33.9).abs() < 1e-9);
        assert!((p.lon - 151.2).abs() < 1e-9);
        assert!(make_geo(0.0, 0.0, "N", "E").is_none());
        assert!(make_geo(100.0, 10.0, "N", "E").is_none());
    }

    #[test]
    fn decodes_old_compressed_location_records() {
        let mut decomp = flate2::Decompress::new(false);
        let mut scratch = Vec::new();
        let point = Some(GeoPoint {
            lat: 42.5,
            lon: -74.25,
        });
        for source in [LocationSource::Exif, LocationSource::ICloud] {
            for location in [point, None] {
                let entry = CachedLocation {
                    modified: 1,
                    size: 2,
                    point: location,
                    source,
                };
                let raw = encode_payload(&entry);
                let old = crate::cache::compress(&raw);
                assert_eq!(
                    decode_payload(&mut decomp, &mut scratch, &old),
                    Some((location, source))
                );
                assert_eq!(
                    decode_payload(&mut decomp, &mut scratch, &raw),
                    Some((location, source))
                );
            }
        }
    }

    /// Small JPEG with EXIF GPS: 42.5 N, 74.25 E.
    fn gps_jpeg_bytes() -> Vec<u8> {
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes());
        // IFD0: one entry, the GPS IFD pointer.
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x8825u16.to_le_bytes());
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(tiff.len(), 26);
        // GPS IFD: four entries.
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&2u32.to_le_bytes());
        tiff.extend_from_slice(&[b'N', 0, 0, 0]);
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes());
        tiff.extend_from_slice(&3u32.to_le_bytes());
        tiff.extend_from_slice(&80u32.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&2u32.to_le_bytes());
        tiff.extend_from_slice(&[b'E', 0, 0, 0]);
        tiff.extend_from_slice(&4u16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes());
        tiff.extend_from_slice(&3u32.to_le_bytes());
        tiff.extend_from_slice(&104u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(tiff.len(), 80);
        // Latitude 42.5 = 42/1, 30/1, 0/1.
        for (num, den) in [(42u32, 1u32), (30, 1), (0, 1)] {
            tiff.extend_from_slice(&num.to_le_bytes());
            tiff.extend_from_slice(&den.to_le_bytes());
        }
        // Longitude 74.25 = 74/1, 15/1, 0/1.
        for (num, den) in [(74u32, 1u32), (15, 1), (0, 1)] {
            tiff.extend_from_slice(&num.to_le_bytes());
            tiff.extend_from_slice(&den.to_le_bytes());
        }
        assert_eq!(tiff.len(), 128);
        let mut jpeg = Vec::new();
        jpeg.extend_from_slice(&[0xFF, 0xD8]);
        let payload_len = 6 + tiff.len();
        jpeg.extend_from_slice(&[0xFF, 0xE1]);
        jpeg.extend_from_slice(&((payload_len + 2) as u16).to_be_bytes());
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&tiff);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        jpeg
    }

    #[test]
    fn scan_helpers_read_temp_files_and_save_locations() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_location_scan_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nested = dir.join("trip");
        std::fs::create_dir_all(&nested).unwrap();
        let gps = nested.join("located.jpg");
        let plain = nested.join("plain.jpg");
        let notes = nested.join("notes.txt");
        std::fs::write(&gps, gps_jpeg_bytes()).unwrap();
        std::fs::write(&plain, [0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
        std::fs::write(&notes, b"not a photo").unwrap();
        let expected = GeoPoint {
            lat: 42.5,
            lon: 74.25,
        };
        assert_eq!(read_exif_location(&gps), Some(expected));
        assert_eq!(read_exif_location(&plain), None);

        let file_entry = |path: &Path| -> LocationFile {
            let meta = std::fs::metadata(path).unwrap();
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            (path_key(path), path.to_path_buf(), modified, meta.len())
        };
        let files = vec![file_entry(&gps), file_entry(&notes)];
        let cancel = AtomicBool::new(false);
        let entries = read_locations_for_files(&files, &cancel);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].1.point, Some(expected));
        assert_eq!(entries[0].1.source, LocationSource::Exif);

        let (checked, scanned) = scan_folders_for_locations(std::slice::from_ref(&dir), &cancel);
        assert_eq!(checked, 2);
        assert_eq!(scanned.len(), 2);
        let located = scanned
            .iter()
            .find(|(key, _)| *key == path_key(&gps))
            .unwrap();
        assert_eq!(located.1.point, Some(expected));
        let missing = scanned
            .iter()
            .find(|(key, _)| *key == path_key(&plain))
            .unwrap();
        assert_eq!(missing.1.point, None);

        let db_dir = dir.join("db");
        std::fs::create_dir_all(&db_dir).unwrap();
        let store = LocationStore::new(db_dir.join("locations.db"));
        let stale = vec![(
            "stale".to_string(),
            CachedLocation {
                modified: 1,
                size: 2,
                point: Some(expected),
                source: LocationSource::Exif,
            },
        )];
        store.apply(&stale, &[]).unwrap();

        let done = scan_libraries_and_apply(&store, std::slice::from_ref(&dir), &cancel);
        assert!(done.error.is_none());
        assert_eq!(done.scanned, 2);
        assert_eq!(done.found, 1);
        assert!(!done.replaces);
        assert_eq!(done.generation, store.generation());
        assert_eq!(done.points.get(&path_key(&gps)), Some(&expected));
        // Adding locations keeps existing rows.
        assert_eq!(store.points().len(), 2);

        let regenerated = regenerate_locations(&store, &[file_entry(&gps)], &cancel);
        assert!(regenerated.error.is_none());
        assert!(regenerated.replaces);
        assert_eq!(regenerated.scanned, 1);
        assert_eq!(regenerated.found, 1);
        assert_eq!(regenerated.generation, store.generation());
        let points = store.points();
        assert_eq!(points.len(), 1);
        assert_eq!(points.get(&path_key(&gps)), Some(&expected));
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_reset_and_scan_keep_rows_and_app_points_consistent() {
        use std::sync::Barrier;

        let dir = std::env::temp_dir().join(format!(
            "bunnery_location_reset_scan_race_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let library = dir.join("library");
        std::fs::create_dir_all(&library).unwrap();
        let reset_path = library.join("reset.jpg");
        let scan_path = library.join("scan.jpg");
        let bytes = gps_jpeg_bytes();
        std::fs::write(&reset_path, &bytes).unwrap();
        std::fs::write(&scan_path, &bytes).unwrap();
        let expected = GeoPoint {
            lat: 42.5,
            lon: 74.25,
        };
        let reset_key = path_key(&reset_path);
        let scan_key = path_key(&scan_path);
        let file_entry = |path: &Path| -> LocationFile {
            let meta = std::fs::metadata(path).unwrap();
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            (path_key(path), path.to_path_buf(), modified, meta.len())
        };
        let reset_files = vec![file_entry(&reset_path)];
        let roots = vec![library.clone()];

        let db_dir = dir.join("db");
        std::fs::create_dir_all(&db_dir).unwrap();
        let store = LocationStore::new(db_dir.join("locations.db"));
        // Old rows that a reset must remove from the database.
        let stale = vec![(
            "stale".to_string(),
            CachedLocation {
                modified: 1,
                size: 2,
                point: Some(GeoPoint {
                    lat: 10.0,
                    lon: 20.0,
                }),
                source: LocationSource::Exif,
            },
        )];
        store.apply(&stale, &[]).unwrap();

        // The reset worker starts after the app marks the reset, while a scan
        // worker starts at the same time and contends for the write lock.
        store.begin_reset();
        let barrier = std::sync::Arc::new(Barrier::new(2));
        let reset_store = store.clone();
        let scan_store = store.clone();
        let reset_barrier = barrier.clone();
        let scan_barrier = barrier.clone();
        let reset_cancel = AtomicBool::new(false);
        let scan_cancel = AtomicBool::new(false);
        let reset_thread = std::thread::spawn(move || {
            reset_barrier.wait();
            regenerate_locations(&reset_store, &reset_files, &reset_cancel)
        });
        let scan_thread = std::thread::spawn(move || {
            scan_barrier.wait();
            scan_libraries_and_apply(&scan_store, &roots, &scan_cancel)
        });
        let reset_done = reset_thread.join().unwrap();
        let scan_done = scan_thread.join().unwrap();

        assert!(reset_done.error.is_none());
        assert!(scan_done.error.is_none());
        assert!(reset_done.replaces);
        assert!(!scan_done.replaces);
        assert_eq!(reset_done.scanned, 1);
        assert_eq!(reset_done.found, 1);
        assert_eq!(scan_done.scanned, 2);
        assert_eq!(scan_done.found, 2);
        assert_eq!(scan_done.points.len(), 2);

        let final_generation = store.generation();
        assert_eq!(reset_done.generation, final_generation);
        let stored = store.points();
        assert!(!stored.contains_key("stale"));
        assert_eq!(stored.get(&reset_key), Some(&expected));
        if scan_done.generation == final_generation {
            // The scan ran after the reset and saved both files.
            assert_eq!(stored.len(), 2);
            assert_eq!(stored.get(&scan_key), Some(&expected));
        } else {
            // The reset ran after the scan and replaced its rows.
            assert_eq!(stored.len(), 1);
            assert!(!stored.contains_key(&scan_key));
        }

        // The app clears its points when a reset starts, ignores results from
        // an older generation, and must match the database for either arrival
        // order of the reset and scan results.
        for order in [[&reset_done, &scan_done], [&scan_done, &reset_done]] {
            let mut app_locations = HashMap::new();
            for done in order {
                if done.generation == store.generation() {
                    apply_location_points(&mut app_locations, done.replaces, done.points.clone());
                }
            }
            assert_eq!(app_locations, stored);
        }

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_bumps_generation_and_regenerate_is_one_step() {
        let dir = std::env::temp_dir().join(format!(
            "bunnery_location_generation_test_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("locations.db");
        let _ = std::fs::remove_file(&path);
        let store = LocationStore::new(path.clone());
        let copy = store.clone();
        let entries = vec![(
            "old".to_string(),
            CachedLocation {
                modified: 1,
                size: 2,
                point: Some(GeoPoint {
                    lat: 42.5,
                    lon: -74.25,
                }),
                source: LocationSource::Exif,
            },
        )];
        store.apply(&entries, &[]).unwrap();
        assert_eq!(store.generation(), 0);
        assert_eq!(copy.generation(), 0);

        let cancel = AtomicBool::new(false);
        let done = regenerate_locations(&copy, &[], &cancel);
        assert!(done.replaces);
        assert_eq!(done.generation, 1);
        assert_eq!(store.generation(), 1);
        assert!(done.error.is_none());
        assert!(store.load_all().is_empty());

        copy.clear().unwrap();
        assert_eq!(store.generation(), 2);
        drop(store);
        drop(copy);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn location_store_round_trip_compresses_payload() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_location_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("locations.db");
        let _ = std::fs::remove_file(&path);
        let store = LocationStore::new(path.clone());
        let entries = vec![
            (
                "a".to_string(),
                CachedLocation {
                    modified: 1,
                    size: 2,
                    point: Some(GeoPoint {
                        lat: 42.5,
                        lon: -74.25,
                    }),
                    source: LocationSource::Exif,
                },
            ),
            (
                "b".to_string(),
                CachedLocation {
                    modified: 3,
                    size: 4,
                    point: None,
                    source: LocationSource::Exif,
                },
            ),
        ];
        store.apply(&entries, &[]).unwrap();
        let loaded = store.load_all();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.get("a"), Some(&entries[0].1));
        assert_eq!(loaded.get("b"), Some(&entries[1].1));
        let points = store.points();
        assert_eq!(points.len(), 1);
        assert_eq!(
            points.get("a"),
            Some(&GeoPoint {
                lat: 42.5,
                lon: -74.25
            })
        );
        store.apply(&[], &["a".to_string()]).unwrap();
        assert_eq!(store.load_all().len(), 1);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_removes_all_cached_locations() {
        let dir = std::env::temp_dir().join(format!(
            "bunnery_location_clear_test_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("locations.db");
        let _ = std::fs::remove_file(&path);
        let store = LocationStore::new(path.clone());
        let entries = vec![
            (
                "a".to_string(),
                CachedLocation {
                    modified: 1,
                    size: 2,
                    point: Some(GeoPoint {
                        lat: 42.5,
                        lon: -74.25,
                    }),
                    source: LocationSource::Exif,
                },
            ),
            (
                "b".to_string(),
                CachedLocation {
                    modified: 3,
                    size: 4,
                    point: None,
                    source: LocationSource::ICloud,
                },
            ),
        ];
        store.apply(&entries, &[]).unwrap();
        assert_eq!(store.load_all().len(), 2);

        store.clear().unwrap();

        assert!(store.load_all().is_empty());
        assert!(store.points().is_empty());
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

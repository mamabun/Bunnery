//! Read metadata of iCloud Photos from iCloud's own local database.
//!
//! iCloud for Windows keeps its photo metadata in a SQLite database named
//! `client.db` in its app package folder. The favorite flag is not in the photo
//! file and not in EXIF; it is the `isFavorite` field of the `CPLAsset` record
//! that iCloud stores as a protobuf blob in `server_items.asset_rec`.
//! `fingerprint_paths` maps each asset id to the local file path.
//!
//! `server_items.orig_fingerprint` holds the content checksum of the original
//! file, even when the file is online only. It is base64 of byte `0x01` followed
//! by SHA-1 of `com.apple.XattrObjectSalt\0com.apple.DataObjectSalt\0` and the
//! file bytes. `orig_size` holds the original file size. When `has_edits` is
//! set, the checksum of the edited file is used instead: `full_fingerprint`
//! and `full_size` for photos, or `full_vid_fingerprint` and `full_vid_size`
//! for videos.
//!
//! Bunnery opens this database read-only. It never changes iCloud's data.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};

/// Find iCloud's `client.db`. The current iCloud for Windows app (an MSIX
/// package) keeps it under its package folder; older versions used
/// `%LOCALAPPDATA%\Apple Inc\iCloudPhotoLibrary`.
pub fn find_database() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let local = PathBuf::from(local);
    let packages = local.join("Packages");
    if let Ok(entries) = std::fs::read_dir(&packages) {
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.starts_with("AppleInc.iCloud_"))
                    .unwrap_or(false)
            })
            .collect();
        candidates.sort();
        for package in candidates {
            let db = package
                .join("LocalCache")
                .join("Local")
                .join("Apple Inc")
                .join("iCloudPhotoLibrary")
                .join("client.db");
            if db.is_file() {
                return Some(db);
            }
        }
    }
    let legacy = local
        .join("Apple Inc")
        .join("iCloudPhotoLibrary")
        .join("client.db");
    if legacy.is_file() {
        return Some(legacy);
    }
    None
}

/// Content checksum and size of an iCloud original file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IcloudHash {
    pub size: u64,
    pub checksum: String,
}

/// Small preview images, favorites, locations and content hashes read from
/// iCloud Photos.
#[derive(Default)]
pub struct IcloudData {
    pub favorites: HashSet<String>,
    pub locations: HashMap<String, crate::location::GeoPoint>,
    pub thumbnails: HashMap<String, PathBuf>,
    /// File checksum and size of the downloaded version, keyed by normalized path.
    pub hashes: HashMap<String, IcloudHash>,
}

static DATA: Mutex<Option<IcloudData>> = Mutex::new(None);
/// Serializes database/cache loads so two startup threads cannot read or write
/// the cache at the same time.
static LOAD_LOCK: Mutex<()> = Mutex::new(());
static CACHE_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

fn cached<T>(read: impl FnOnce(&IcloudData) -> T) -> T {
    {
        let slot = DATA.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(data) = slot.as_ref() {
            return read(data);
        }
    }
    let _load = LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    {
        let slot = DATA.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(data) = slot.as_ref() {
            return read(data);
        }
    }
    let loaded = load_all();
    let mut slot = DATA.lock().unwrap_or_else(|e| e.into_inner());
    *slot = Some(loaded);
    read(slot.as_ref().expect("iCloud metadata is loaded"))
}

fn refreshed<T>(read: impl FnOnce(&IcloudData) -> T) -> T {
    let _load = LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let loaded = load_all();
    let mut slot = DATA.lock().unwrap_or_else(|e| e.into_inner());
    *slot = Some(loaded);
    read(slot.as_ref().expect("iCloud metadata is loaded"))
}

/// Cached small preview image for an iCloud file, when iCloud has one in its
/// `ThumbsLow` or `ThumbsHigh` folder. The returned path is the local JPEG in
/// iCloud's package folder.
pub fn thumbnail_for_path(path: &Path) -> Option<PathBuf> {
    cached(|data| data.thumbnails.get(&crate::util::path_key(path)).cloned())
}

/// Load the paths of all iCloud Photos favorites as normalized path keys
/// (the same keys Bunnery uses for photos). Returns an empty set when iCloud
/// is not installed or its database cannot be read.
pub fn load_favorites() -> HashSet<String> {
    refreshed(|data| data.favorites.clone())
}

/// Locations from iCloud Photos as normalized path keys with coordinates.
pub fn load_locations() -> HashMap<String, crate::location::GeoPoint> {
    refreshed(|data| data.locations.clone())
}

/// Original file checksums and sizes from iCloud Photos. These are present
/// even when the file is online only.
pub fn load_hashes() -> HashMap<String, IcloudHash> {
    // The index refresh loads locations from the same iCloud data first, so
    // reuse that snapshot instead of reading the database a third time.
    cached(|data| data.hashes.clone())
}

/// File state of iCloud's database, including its write-ahead log.
#[derive(Clone, Copy)]
struct DbSignature {
    size: u64,
    modified: i64,
    wal_size: u64,
    wal_modified: i64,
}

fn file_state(path: &Path) -> (u64, i64) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (0, 0);
    };
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0);
    (meta.len(), modified)
}

fn db_signature(path: &Path) -> DbSignature {
    let (size, modified) = file_state(path);
    let mut wal = path.as_os_str().to_os_string();
    wal.push("-wal");
    let (wal_size, wal_modified) = file_state(Path::new(&wal));
    DbSignature {
        size,
        modified,
        wal_size,
        wal_modified,
    }
}

fn load_all() -> IcloudData {
    let started = Instant::now();
    let Some(path) = find_database() else {
        crate::logging::info("iCloud Photos database not found");
        return IcloudData::default();
    };
    let signature = db_signature(&path);
    let cache_path = crate::util::app_data_dir().join("icloud_cache.bin");
    if let Some(data) = load_cache(&cache_path, &path, &signature) {
        crate::logging::info(format!(
            "iCloud metadata from cache: {} favorites, {} locations, {} hashes, {} thumbnails in {} ms",
            data.favorites.len(),
            data.locations.len(),
            data.hashes.len(),
            data.thumbnails.len(),
            started.elapsed().as_millis()
        ));
        return data;
    }
    match read_metadata(&path) {
        Ok(data) => {
            save_cache(&cache_path, &path, &signature, &data);
            crate::logging::info(format!(
                "iCloud metadata: {} favorites, {} locations, {} hashes, {} thumbnails in {} ms ({})",
                data.favorites.len(),
                data.locations.len(),
                data.hashes.len(),
                data.thumbnails.len(),
                started.elapsed().as_millis(),
                path.display()
            ));
            data
        }
        Err(e) => {
            crate::logging::warn(format!("could not read iCloud Photos metadata: {e}"));
            IcloudData::default()
        }
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn make_hash(checksum: Option<String>, size: i64) -> Option<IcloudHash> {
    if size <= 0 {
        return None;
    }
    non_empty(checksum).map(|checksum| IcloudHash {
        size: size as u64,
        checksum,
    })
}

/// Pick the checksum of the file iCloud downloads for this asset. Edited
/// photos use the full fingerprint, edited videos use the full video
/// fingerprint, and assets without edited data fall back to the original.
fn choose_icloud_hash(
    has_edits: bool,
    orig: Option<String>,
    orig_size: i64,
    full: Option<String>,
    full_size: i64,
    full_vid: Option<String>,
    full_vid_size: i64,
) -> Option<IcloudHash> {
    if has_edits {
        let edited = if full_vid_size > 0 {
            make_hash(full_vid, full_vid_size)
        } else {
            make_hash(full, full_size)
        };
        if edited.is_some() {
            return edited;
        }
    }
    make_hash(orig, orig_size)
}

fn row_size(row: &rusqlite::Row<'_>, column: usize) -> i64 {
    row.get::<_, Option<i64>>(column)
        .ok()
        .flatten()
        .unwrap_or(0)
}

fn read_metadata(path: &Path) -> Result<IcloudData, String> {
    let mut by_name: HashMap<String, PathBuf> = HashMap::new();
    if let Some(base_dir) = path.parent() {
        for folder in ["ThumbsLow", "ThumbsHigh"] {
            let directory = base_dir.join(folder);
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let thumb_path = entry.path();
                let is_image = thumb_path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| matches!(ext.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png"))
                    .unwrap_or(false);
                if !is_image {
                    continue;
                }
                if let Some(stem) = thumb_path.file_stem().and_then(|stem| stem.to_str()) {
                    by_name
                        .entry(stem.to_ascii_lowercase())
                        .or_insert(thumb_path);
                }
            }
        }
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_URI;
    let conn = Connection::open_with_flags(path, flags).map_err(|e| e.to_string())?;
    let _ = conn.busy_timeout(Duration::from_millis(800));
    let mut stmt = conn
        .prepare(
            "SELECT si.asset_rec, si.master_rec, fp.path,
                    si.asset_id, si.master_id, si.orig_fingerprint,
                    si.full_fingerprint, si.full_vid_fingerprint, si.med_vid_fingerprint,
                    si.orig_size, si.full_size, si.full_vid_size, si.has_edits
             FROM server_items si
             JOIN fingerprint_paths fp ON fp.fingerprint = si.asset_id
             WHERE si.is_deleted = 0 AND si.is_expunged = 0",
        )
        .map_err(|e| e.to_string())?;
    let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
    let mut data = IcloudData::default();
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let asset: Option<Vec<u8>> = row.get(0).map_err(|e| e.to_string())?;
        let master: Option<Vec<u8>> = row.get(1).map_err(|e| e.to_string())?;
        let file_path: String = row.get(2).map_err(|e| e.to_string())?;
        let key = crate::util::path_key(Path::new(&file_path));
        if asset.as_deref().is_some_and(asset_is_favorite) {
            data.favorites.insert(key.clone());
        }
        let point = asset
            .as_deref()
            .and_then(record_location)
            .or_else(|| master.as_deref().and_then(record_location));
        if let Some(point) = point {
            data.locations.insert(key.clone(), point);
        }
        let has_edits = row.get::<_, Option<i64>>(12).ok().flatten().unwrap_or(0) != 0;
        let hash = choose_icloud_hash(
            has_edits,
            row.get::<_, Option<String>>(5).ok().flatten(),
            row_size(row, 9),
            row.get::<_, Option<String>>(6).ok().flatten(),
            row_size(row, 10),
            row.get::<_, Option<String>>(7).ok().flatten(),
            row_size(row, 11),
        );
        if let Some(hash) = hash {
            data.hashes.insert(key.clone(), hash);
        }
        if !by_name.is_empty() {
            let mut chosen = None;
            // Prefer the video poster fingerprints, then the original, asset
            // and full-size fingerprints.
            for column in [7usize, 8, 5, 3, 4, 6] {
                let Ok(Some(value)) = row.get::<_, Option<String>>(column) else {
                    continue;
                };
                if let Some(thumb) = by_name.get(&value.to_ascii_lowercase()) {
                    chosen = Some(thumb.clone());
                    break;
                }
            }
            if let Some(thumb) = chosen {
                data.thumbnails.insert(key, thumb);
            }
        }
    }
    Ok(data)
}

const CACHE_MAGIC: &[u8; 8] = b"BNICLD05";

fn write_string(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

fn save_cache(path: &Path, db_path: &Path, signature: &DbSignature, data: &IcloudData) {
    let mut out = Vec::with_capacity(1024 * 1024);
    out.extend_from_slice(CACHE_MAGIC);
    write_string(&mut out, &db_path.to_string_lossy());
    out.extend_from_slice(&signature.size.to_le_bytes());
    out.extend_from_slice(&signature.modified.to_le_bytes());
    out.extend_from_slice(&signature.wal_size.to_le_bytes());
    out.extend_from_slice(&signature.wal_modified.to_le_bytes());
    out.extend_from_slice(&(data.favorites.len() as u32).to_le_bytes());
    for key in &data.favorites {
        write_string(&mut out, key);
    }
    out.extend_from_slice(&(data.locations.len() as u32).to_le_bytes());
    for (key, point) in &data.locations {
        write_string(&mut out, key);
        out.extend_from_slice(&point.lat.to_le_bytes());
        out.extend_from_slice(&point.lon.to_le_bytes());
    }
    out.extend_from_slice(&(data.thumbnails.len() as u32).to_le_bytes());
    for (key, thumb) in &data.thumbnails {
        write_string(&mut out, key);
        write_string(&mut out, &thumb.to_string_lossy());
    }
    out.extend_from_slice(&(data.hashes.len() as u32).to_le_bytes());
    for (key, hash) in &data.hashes {
        write_string(&mut out, key);
        out.extend_from_slice(&hash.size.to_le_bytes());
        write_string(&mut out, &hash.checksum);
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!(
        "bin.tmp.{}.{}",
        std::process::id(),
        CACHE_WRITE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    if std::fs::write(&tmp, &out).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

struct CacheReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> CacheReader<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(count)?;
        let bytes = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(bytes)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn f64(&mut self) -> Option<f64> {
        Some(f64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
}

fn load_cache(path: &Path, db_path: &Path, signature: &DbSignature) -> Option<IcloudData> {
    const MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024;
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_CACHE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() as u64 > MAX_CACHE_BYTES {
        return None;
    }
    let mut r = CacheReader {
        data: &bytes,
        pos: 0,
    };
    if r.take(8)? != CACHE_MAGIC {
        return None;
    }
    let stored_path = r.string()?;
    if crate::util::path_key(Path::new(&stored_path)) != crate::util::path_key(db_path) {
        return None;
    }
    if r.u64()? != signature.size
        || r.i64()? != signature.modified
        || r.u64()? != signature.wal_size
        || r.i64()? != signature.wal_modified
    {
        return None;
    }
    let mut data = IcloudData::default();
    for _ in 0..r.u32()? {
        data.favorites.insert(r.string()?);
    }
    for _ in 0..r.u32()? {
        let key = r.string()?;
        let lat = r.f64()?;
        let lon = r.f64()?;
        data.locations
            .insert(key, crate::location::GeoPoint { lat, lon });
    }
    for _ in 0..r.u32()? {
        let key = r.string()?;
        let thumb = r.string()?;
        data.thumbnails.insert(key, PathBuf::from(thumb));
    }
    for _ in 0..r.u32()? {
        let key = r.string()?;
        let size = r.u64()?;
        let checksum = r.string()?;
        data.hashes.insert(key, IcloudHash { size, checksum });
    }
    Some(data)
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack.len() >= needle.len()
        && haystack.windows(needle.len()).any(|w| w == needle)
}

fn record_location(buf: &[u8]) -> Option<crate::location::GeoPoint> {
    if !contains_bytes(buf, b"Latitude") {
        return None;
    }
    find_location_in_message(buf, 0)
}

/// Walk protobuf length-delimited fields. Archived metadata is stored as
/// binary plists (`bplist00`) inside those fields; parse only the ones that
/// can hold a `Latitude` key.
fn find_location_in_message(buf: &[u8], depth: u8) -> Option<crate::location::GeoPoint> {
    if depth > 8 {
        return None;
    }
    let mut pos = 0usize;
    while pos < buf.len() {
        let key = read_varint(buf, &mut pos)?;
        let wire = key & 7;
        if wire == 2 {
            let data = read_bytes(buf, &mut pos)?;
            if data.starts_with(b"bplist00") {
                if contains_bytes(data, b"Latitude")
                    && let Ok(value) = plist::Value::from_reader(std::io::Cursor::new(data))
                    && let Some(point) = plist_location(&value)
                {
                    return Some(point);
                }
            } else if depth < 8
                && contains_bytes(data, b"Latitude")
                && let Some(point) = find_location_in_message(data, depth + 1)
            {
                return Some(point);
            }
        } else if skip_field(buf, &mut pos, wire).is_none() {
            return None;
        }
    }
    None
}

fn plist_number(value: &plist::Value) -> Option<f64> {
    match value {
        plist::Value::Real(x) => Some(*x),
        plist::Value::Integer(i) => i.as_signed().map(|n| n as f64),
        plist::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn plist_string(value: &plist::Value) -> Option<String> {
    match value {
        plist::Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// Find a dictionary with `Latitude` and `Longitude` values anywhere in a
/// plist value.
fn plist_location(value: &plist::Value) -> Option<crate::location::GeoPoint> {
    plist_location_at(value, 0)
}

fn plist_location_at(value: &plist::Value, depth: u8) -> Option<crate::location::GeoPoint> {
    if depth > 32 {
        return None;
    }
    match value {
        plist::Value::Dictionary(dict) => {
            let lat = dict.get("Latitude").and_then(plist_number);
            let lon = dict.get("Longitude").and_then(plist_number);
            if let (Some(lat), Some(lon)) = (lat, lon) {
                let lat_ref = dict
                    .get("LatitudeRef")
                    .and_then(plist_string)
                    .unwrap_or_default();
                let lon_ref = dict
                    .get("LongitudeRef")
                    .and_then(plist_string)
                    .unwrap_or_default();
                if let Some(point) = crate::location::make_geo(lat, lon, &lat_ref, &lon_ref) {
                    return Some(point);
                }
            }
            for child in dict.values() {
                if let Some(point) = plist_location_at(child, depth + 1) {
                    return Some(point);
                }
            }
            None
        }
        plist::Value::Array(items) => items
            .iter()
            .find_map(|item| plist_location_at(item, depth + 1)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Minimal protobuf reader for the CPLAsset record
// ---------------------------------------------------------------------------

fn read_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut result: u64 = 0;
    let mut shift = 0u32;
    loop {
        let byte = *buf.get(*pos)?;
        *pos += 1;
        result |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

fn read_bytes<'a>(buf: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    let len = read_varint(buf, pos)? as usize;
    let end = pos.checked_add(len)?;
    let data = buf.get(*pos..end)?;
    *pos = end;
    Some(data)
}

fn skip_field(buf: &[u8], pos: &mut usize, wire: u64) -> Option<()> {
    match wire {
        0 => {
            read_varint(buf, pos)?;
        }
        1 => {
            let end = pos.checked_add(8)?;
            if end > buf.len() {
                return None;
            }
            *pos = end;
        }
        2 => {
            read_bytes(buf, pos)?;
        }
        5 => {
            let end = pos.checked_add(4)?;
            if end > buf.len() {
                return None;
            }
            *pos = end;
        }
        _ => return None,
    }
    Some(())
}

/// True when a `CPLAsset` protobuf blob has the `isFavorite` field set to true.
fn asset_is_favorite(buf: &[u8]) -> bool {
    message_has_favorite(buf, 0)
}

fn message_has_favorite(buf: &[u8], depth: u8) -> bool {
    if depth > 8 {
        return false;
    }
    let mut pos = 0usize;
    while pos < buf.len() {
        let Some(key) = read_varint(buf, &mut pos) else {
            return false;
        };
        let field = key >> 3;
        let wire = key & 7;
        if wire == 2 {
            let Some(data) = read_bytes(buf, &mut pos) else {
                return false;
            };
            if field == 7 {
                if favorite_entry(data) {
                    return true;
                }
            } else if message_has_favorite(data, depth + 1) {
                return true;
            }
        } else if skip_field(buf, &mut pos, wire).is_none() {
            return false;
        }
    }
    false
}

/// One record field entry: `{ 1: { 1: name }, 2: { 4: value } }`.
fn favorite_entry(entry: &[u8]) -> bool {
    let mut pos = 0usize;
    let mut is_favorite = false;
    let mut is_true = false;
    while pos < entry.len() {
        let Some(key) = read_varint(entry, &mut pos) else {
            return false;
        };
        let field = key >> 3;
        let wire = key & 7;
        if wire == 2 {
            let Some(data) = read_bytes(entry, &mut pos) else {
                return false;
            };
            if field == 1 {
                is_favorite = field_name(data).as_deref() == Some("isFavorite");
            } else if field == 2 && is_favorite {
                is_true = bool_value(data);
            }
        } else if skip_field(entry, &mut pos, wire).is_none() {
            return false;
        }
    }
    is_favorite && is_true
}

fn field_name(data: &[u8]) -> Option<String> {
    let mut pos = 0usize;
    while pos < data.len() {
        let key = read_varint(data, &mut pos)?;
        let field = key >> 3;
        let wire = key & 7;
        if wire == 2 {
            let bytes = read_bytes(data, &mut pos)?;
            if field == 1 {
                return String::from_utf8(bytes.to_vec()).ok();
            }
        } else {
            skip_field(data, &mut pos, wire)?;
        }
    }
    None
}

fn bool_value(data: &[u8]) -> bool {
    let mut pos = 0usize;
    let mut result = false;
    while pos < data.len() {
        let Some(key) = read_varint(data, &mut pos) else {
            return false;
        };
        let field = key >> 3;
        let wire = key & 7;
        if wire == 0 {
            let Some(value) = read_varint(data, &mut pos) else {
                return false;
            };
            if field == 4 {
                result = value != 0;
            }
        } else if skip_field(data, &mut pos, wire).is_none() {
            return false;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_varint(out: &mut Vec<u8>, mut value: u64) {
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                break;
            }
        }
    }

    fn push_bytes_field(out: &mut Vec<u8>, field: u64, data: &[u8]) {
        push_varint(out, (field << 3) | 2);
        push_varint(out, data.len() as u64);
        out.extend_from_slice(data);
    }

    fn push_varint_field(out: &mut Vec<u8>, field: u64, value: u64) {
        push_varint(out, field << 3);
        push_varint(out, value);
    }

    fn record_with_favorite(value: u64) -> Vec<u8> {
        // Name message: { 1: "isFavorite" }
        let mut name = Vec::new();
        push_bytes_field(&mut name, 1, b"isFavorite");
        // Value message: { 1: 7 (type), 4: value, 13: 0 }
        let mut val = Vec::new();
        push_varint_field(&mut val, 1, 7);
        push_varint_field(&mut val, 4, value);
        push_varint_field(&mut val, 13, 0);
        // Entry: { 1: name, 2: value }
        let mut entry = Vec::new();
        push_bytes_field(&mut entry, 1, &name);
        push_bytes_field(&mut entry, 2, &val);
        // Record: { 7: entry }
        let mut record = Vec::new();
        push_bytes_field(&mut record, 7, &entry);
        // Outer wrapper: { 1: record }
        let mut outer = Vec::new();
        push_bytes_field(&mut outer, 1, &record);
        let mut blob = Vec::new();
        push_bytes_field(&mut blob, 0, &outer);
        blob
    }

    #[test]
    fn reads_favorite_flag_from_asset_blob() {
        assert!(asset_is_favorite(&record_with_favorite(1)));
        assert!(!asset_is_favorite(&record_with_favorite(0)));
        assert!(!asset_is_favorite(b"not protobuf"));
        assert!(!asset_is_favorite(&[]));
    }

    #[test]
    fn plist_location_reads_gps_values_with_refs() {
        let mut dict = plist::Dictionary::new();
        dict.insert("Latitude".to_string(), plist::Value::Real(42.5));
        dict.insert("Longitude".to_string(), plist::Value::Real(74.25));
        dict.insert(
            "LatitudeRef".to_string(),
            plist::Value::String("N".to_string()),
        );
        dict.insert(
            "LongitudeRef".to_string(),
            plist::Value::String("W".to_string()),
        );
        let point = plist_location(&plist::Value::Dictionary(dict)).unwrap();
        assert!((point.lat - 42.5).abs() < 1e-9);
        assert!((point.lon + 74.25).abs() < 1e-9);
        assert!(plist_location(&plist::Value::String("none".to_string())).is_none());
    }

    #[test]
    fn edited_asset_uses_full_fingerprint_and_size() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_icloud_hash_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("client.db");
        let edited_photo = dir.join("edited.jpg");
        let edited_video = dir.join("edited.mp4");
        let plain_photo = dir.join("plain.jpg");
        let fallback_photo = dir.join("fallback.jpg");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE server_items (
                    asset_rec BLOB,
                    master_rec BLOB,
                    asset_id TEXT,
                    master_id TEXT,
                    orig_fingerprint TEXT,
                    full_fingerprint TEXT,
                    full_vid_fingerprint TEXT,
                    med_vid_fingerprint TEXT,
                    orig_size INTEGER,
                    full_size INTEGER,
                    full_vid_size INTEGER,
                    has_edits INTEGER,
                    is_deleted INTEGER,
                    is_expunged INTEGER
                );
                CREATE TABLE fingerprint_paths (fingerprint TEXT, path TEXT);",
            )
            .unwrap();
            let rows = [
                (
                    "edited-asset",
                    &edited_photo,
                    Some("orig-photo"),
                    Some("full-photo"),
                    None::<&str>,
                    100,
                    80,
                    0,
                    1,
                ),
                (
                    "video-asset",
                    &edited_video,
                    Some("orig-video"),
                    Some("poster-photo"),
                    Some("full-video"),
                    200,
                    20,
                    150,
                    1,
                ),
                (
                    "plain-asset",
                    &plain_photo,
                    Some("orig-plain"),
                    Some("other-photo"),
                    None::<&str>,
                    50,
                    40,
                    0,
                    0,
                ),
                (
                    "fallback-asset",
                    &fallback_photo,
                    Some("orig-fallback"),
                    None::<&str>,
                    None::<&str>,
                    60,
                    0,
                    0,
                    1,
                ),
            ];
            for (asset, path, orig, full, full_vid, orig_size, full_size, full_vid_size, edits) in
                rows
            {
                conn.execute(
                    "INSERT INTO server_items (
                        asset_id, orig_fingerprint, full_fingerprint, full_vid_fingerprint,
                        orig_size, full_size, full_vid_size, has_edits, is_deleted, is_expunged
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, 0)",
                    rusqlite::params![
                        asset,
                        orig,
                        full,
                        full_vid,
                        orig_size,
                        full_size,
                        full_vid_size,
                        edits
                    ],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO fingerprint_paths (fingerprint, path) VALUES (?1, ?2)",
                    rusqlite::params![asset, path.to_string_lossy().as_ref()],
                )
                .unwrap();
            }
        }
        let data = read_metadata(&db_path).unwrap();
        let hash = |path: &Path| data.hashes.get(&crate::util::path_key(path)).unwrap();
        assert_eq!(
            hash(&edited_photo),
            &IcloudHash {
                size: 80,
                checksum: "full-photo".to_string(),
            }
        );
        assert_eq!(
            hash(&edited_video),
            &IcloudHash {
                size: 150,
                checksum: "full-video".to_string(),
            }
        );
        assert_eq!(
            hash(&plain_photo),
            &IcloudHash {
                size: 50,
                checksum: "orig-plain".to_string(),
            }
        );
        assert_eq!(
            hash(&fallback_photo),
            &IcloudHash {
                size: 60,
                checksum: "orig-fallback".to_string(),
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_cache_saves_use_unique_temp_files() {
        let dir = std::env::temp_dir().join(format!(
            "bunnery_icloud_cache_race_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("client.db");
        let cache_path = dir.join("icloud_cache.bin");
        let signature = DbSignature {
            size: 123,
            modified: 456,
            wal_size: 0,
            wal_modified: 0,
        };
        let mut threads = Vec::new();
        for round in 0..8 {
            let cache_path = cache_path.clone();
            let db_path = db_path.clone();
            threads.push(std::thread::spawn(move || {
                let mut data = IcloudData::default();
                data.favorites.insert(format!("favorite-{round}"));
                for _ in 0..10 {
                    save_cache(&cache_path, &db_path, &signature, &data);
                }
            }));
        }
        for thread in threads {
            thread.join().unwrap();
        }
        let loaded = load_cache(&cache_path, &db_path, &signature).expect("saved cache");
        assert_eq!(loaded.favorites.len(), 1);
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "temporary cache files left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "reads the real iCloud database on this PC"]
    fn live_icloud_database_has_locations() {
        let Some(path) = find_database() else {
            eprintln!("iCloud database not found; skipping");
            return;
        };
        let data = read_metadata(&path).expect("read iCloud metadata");
        eprintln!("iCloud locations found: {}", data.locations.len());
    }

    #[test]
    #[ignore = "reads the real iCloud database on this PC"]
    fn live_icloud_database_has_favorites() {
        let Some(path) = find_database() else {
            eprintln!("iCloud database not found; skipping");
            return;
        };
        let data = read_metadata(&path).expect("read iCloud metadata");
        eprintln!(
            "iCloud favorites found: {}, hashes found: {}",
            data.favorites.len(),
            data.hashes.len()
        );
        assert!(
            data.hashes
                .values()
                .all(|hash| hash.size > 0 && !hash.checksum.is_empty())
        );
    }
}

//! Cache databases: thumbnails (JPEG, kept in size ranges) and location data.
//! Each lives in its own SQLite file next to the index.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
#[cfg(test)]
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egui::ColorImage;
#[cfg(test)]
use flate2::Compression;
#[cfg(test)]
use flate2::read::DeflateDecoder;
#[cfg(test)]
use flate2::write::DeflateEncoder;
use image::codecs::jpeg::{JpegDecoder, JpegEncoder};
use image::{DynamicImage, RgbImage};
use rusqlite::{Connection, OptionalExtension, params};

use crate::util::{THUMB_CACHE_VERSION, ensure_dir};

/// JPEG quality for cached thumbnails.
const THUMB_JPEG_QUALITY: u8 = 85;

/// Largest cache blob we accept.
const MAX_THUMB_BLOB_BYTES: usize = 4 * 1024 * 1024;

/// SQLite application id marking that orphan cleanup has run at least once.
const THUMB_CLEANUP_MARK: i64 = 0x4255_4E4E;

/// Compress bytes with deflate. Older location records use this format.
#[cfg(test)]
pub fn compress(data: &[u8]) -> Vec<u8> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(6));
    if encoder.write_all(data).is_err() {
        return Vec::new();
    }
    encoder.finish().unwrap_or_default()
}

#[cfg(test)]
pub fn decompress(data: &[u8]) -> Option<Vec<u8>> {
    let decoder = DeflateDecoder::new(data);
    let mut out = Vec::new();
    decoder
        .take(MAX_THUMB_BLOB_BYTES as u64 + 1)
        .read_to_end(&mut out)
        .ok()?;
    if out.len() > MAX_THUMB_BLOB_BYTES {
        return None;
    }
    Some(out)
}

const THUMBS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS thumbs (
    key TEXT NOT NULL,
    modified INTEGER NOT NULL,
    size INTEGER NOT NULL,
    version INTEGER NOT NULL,
    bucket INTEGER NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    data BLOB NOT NULL,
    PRIMARY KEY (key, modified, size, version, bucket)
);";

const THUMBS_INDEX: &str = "CREATE INDEX IF NOT EXISTS thumbs_version ON thumbs (version);";

/// One shared SQLite connection for the thumbnail workers. Opening a new
/// connection for every cached thumbnail was a large cost while scrolling, and
/// several connections writing at once caused lock warnings.
#[derive(Clone)]
pub struct ThumbCache {
    conn: Arc<Mutex<Connection>>,
}

impl ThumbCache {
    pub fn new(path: PathBuf) -> Self {
        if let Some(parent) = path.parent() {
            ensure_dir(parent);
        }
        let conn = match Self::open_database(&path) {
            Ok(conn) => conn,
            Err(e) => {
                crate::logging::warn(format!("could not open the thumbnail cache: {e}"));
                let conn = Connection::open_in_memory().expect("in-memory SQLite");
                let _ = conn.busy_timeout(std::time::Duration::from_millis(2500));
                let _ = conn.pragma_update(None, "synchronous", "NORMAL");
                let _ = conn.execute_batch(THUMBS_SCHEMA);
                conn
            }
        };
        Self {
            conn: Arc::new(Mutex::new(conn)),
        }
    }

    fn open_database(path: &std::path::Path) -> rusqlite::Result<Connection> {
        let conn = Connection::open(path)?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(2500));
        // WAL is a database-wide setting. Set it once here, not on every
        // query, so parallel workers do not wait for a database lock.
        let _: String =
            conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(THUMBS_SCHEMA)?;
        conn.execute_batch(THUMBS_INDEX)?;
        // Drop rows from old cache versions on every open. The version index
        // keeps this fast, and it also cleans up after a downgraded build.
        let stored_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let removed = conn.execute(
            "DELETE FROM thumbs WHERE version != ?1",
            params![THUMB_CACHE_VERSION as i64],
        )?;
        if stored_version != THUMB_CACHE_VERSION as i64 {
            if removed > 0 {
                let _ = conn.execute_batch("VACUUM");
            }
            conn.pragma_update(None, "user_version", THUMB_CACHE_VERSION as i64)?;
        }
        Ok(conn)
    }

    /// True before the first orphan cleanup has completed on this database.
    pub fn cleanup_pending(&self) -> bool {
        let conn = self.conn.lock().unwrap();
        let mark: i64 = conn
            .query_row("PRAGMA application_id", [], |row| row.get(0))
            .unwrap_or(0);
        mark != THUMB_CLEANUP_MARK
    }

    /// Remove thumbnails for deleted photos and for old versions of photos
    /// that changed. Returns the removed row count and whether the file was
    /// compacted. The thumbnail table is scanned only when this is called.
    pub fn prune(&self, live: &HashMap<String, (i64, u64)>) -> Result<(usize, bool), String> {
        let mut conn = self.conn.lock().unwrap();
        let mut obsolete_keys: HashSet<String> = HashSet::new();
        let mut stale_versions: Vec<(String, i64, i64)> = Vec::new();
        {
            let mut stmt = conn
                .prepare("SELECT DISTINCT key, modified, size FROM thumbs")
                .map_err(|e| e.to_string())?;
            let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
            while let Some(row) = rows.next().map_err(|e| e.to_string())? {
                let key: String = row.get(0).map_err(|e| e.to_string())?;
                let modified: i64 = row.get(1).map_err(|e| e.to_string())?;
                let size: i64 = row.get(2).map_err(|e| e.to_string())?;
                match live.get(&key) {
                    Some(&(live_modified, live_size))
                        if modified == live_modified && size == live_size as i64 => {}
                    Some(_) => stale_versions.push((key, modified, size)),
                    None => {
                        obsolete_keys.insert(key);
                    }
                }
            }
        }
        let mut removed = 0usize;
        if !obsolete_keys.is_empty() || !stale_versions.is_empty() {
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            {
                let mut delete_key = tx
                    .prepare("DELETE FROM thumbs WHERE key = ?1")
                    .map_err(|e| e.to_string())?;
                for key in &obsolete_keys {
                    removed += delete_key
                        .execute(params![key])
                        .map_err(|e| e.to_string())?;
                }
                let mut delete_version = tx
                    .prepare("DELETE FROM thumbs WHERE key = ?1 AND modified = ?2 AND size = ?3")
                    .map_err(|e| e.to_string())?;
                for (key, modified, size) in &stale_versions {
                    removed += delete_version
                        .execute(params![key, modified, size])
                        .map_err(|e| e.to_string())?;
                }
            }
            tx.commit().map_err(|e| e.to_string())?;
        }
        let mark: i64 = conn
            .query_row("PRAGMA application_id", [], |row| row.get(0))
            .unwrap_or(0);
        if mark != THUMB_CLEANUP_MARK {
            conn.pragma_update(None, "application_id", THUMB_CLEANUP_MARK)
                .map_err(|e| e.to_string())?;
        }
        let mut vacuumed = false;
        if removed > 0 {
            let page_count: i64 = conn
                .query_row("PRAGMA page_count", [], |row| row.get(0))
                .unwrap_or(0);
            let free_pages: i64 = conn
                .query_row("PRAGMA freelist_count", [], |row| row.get(0))
                .unwrap_or(0);
            if free_pages > 0
                && (removed >= 256 || free_pages * 4 >= page_count)
                && conn.execute_batch("VACUUM").is_ok()
            {
                // The new pages live in the WAL until it is checkpointed, so
                // truncate the WAL to make thumbnails.db itself smaller now.
                let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
                vacuumed = true;
                let _ = conn.pragma_update(None, "application_id", THUMB_CLEANUP_MARK);
            }
        }
        Ok((removed, vacuumed))
    }

    /// Delete every stored thumbnail and reclaim its disk space.
    pub fn clear(&self) -> Result<(), String> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM thumbs", [])
            .map_err(|e| e.to_string())?;
        let _ = conn.execute_batch("VACUUM");
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
        Ok(())
    }

    /// Load a cached thumbnail for this file state and size range.
    pub fn load(
        &self,
        key: &str,
        modified: i64,
        size: u64,
        version: u32,
        bucket: u32,
    ) -> Option<ColorImage> {
        let row: Option<(i64, i64, Vec<u8>)> = {
            let conn = self.conn.lock().unwrap();
            let mut stmt = conn
                .prepare_cached(
                    "SELECT width, height, data FROM thumbs
                     WHERE key = ?1 AND modified = ?2 AND size = ?3 AND version = ?4 AND bucket = ?5
                       AND length(data) <= ?6",
                )
                .ok()?;
            stmt.query_row(
                params![
                    key,
                    modified,
                    size as i64,
                    version as i64,
                    bucket as i64,
                    MAX_THUMB_BLOB_BYTES as i64
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .ok()?
        };
        let (width, height, blob) = row?;
        if blob.len() > MAX_THUMB_BLOB_BYTES {
            return None;
        }
        let decoder = JpegDecoder::new(Cursor::new(blob.as_slice())).ok()?;
        let image = DynamicImage::from_decoder(decoder).ok()?;
        if image.width() as i64 != width || image.height() as i64 != height {
            return None;
        }
        let rgba = image.to_rgba8();
        Some(ColorImage::from_rgba_unmultiplied(
            [width as usize, height as usize],
            rgba.as_raw(),
        ))
    }

    /// Store a thumbnail as a quality-85 JPEG blob.
    pub fn store(
        &self,
        key: &str,
        modified: i64,
        size: u64,
        version: u32,
        bucket: u32,
        image: &ColorImage,
    ) -> Result<(), String> {
        let width = image.width() as u32;
        let height = image.height() as u32;
        let mut rgb = Vec::with_capacity(image.pixels().len() * 3);
        for pixel in image.pixels() {
            rgb.extend_from_slice(&[pixel.r(), pixel.g(), pixel.b()]);
        }
        let rgb_image = RgbImage::from_raw(width, height, rgb)
            .ok_or_else(|| "could not build the thumbnail image".to_string())?;
        let mut data = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut data, THUMB_JPEG_QUALITY);
        encoder
            .encode_image(&rgb_image)
            .map_err(|e| format!("could not encode the thumbnail: {e}"))?;
        if data.is_empty() {
            return Err("could not encode the thumbnail".to_string());
        }
        self.insert_blob(key, modified, size, version, bucket, width, height, &data)
    }

    /// Store a pre-encoded JPEG thumbnail blob without re-encoding it.
    #[allow(clippy::too_many_arguments)]
    pub fn store_jpeg(
        &self,
        key: &str,
        modified: i64,
        size: u64,
        version: u32,
        bucket: u32,
        width: u32,
        height: u32,
        data: &[u8],
    ) -> Result<(), String> {
        if !data.starts_with(&[0xFF, 0xD8]) {
            return Err("the thumbnail is not a JPEG".to_string());
        }
        if data.len() > MAX_THUMB_BLOB_BYTES {
            return Err("the thumbnail is too large".to_string());
        }
        self.insert_blob(key, modified, size, version, bucket, width, height, data)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_blob(
        &self,
        key: &str,
        modified: i64,
        size: u64,
        version: u32,
        bucket: u32,
        width: u32,
        height: u32,
        data: &[u8],
    ) -> Result<(), String> {
        for attempt in 0..4 {
            let result = {
                let conn = self.conn.lock().unwrap();
                let mut stmt = conn
                    .prepare_cached(
                        "INSERT OR REPLACE INTO thumbs (key, modified, size, version, bucket, width, height, data)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    )
                    .map_err(|e| e.to_string())?;
                stmt.execute(params![
                    key,
                    modified,
                    size as i64,
                    version as i64,
                    bucket as i64,
                    width as i64,
                    height as i64,
                    data
                ])
                .map(|_| ())
                .map_err(|e| e.to_string())
            };
            match result {
                Ok(()) => return Ok(()),
                Err(e) if attempt < 3 && is_busy_message(&e) => {
                    std::thread::sleep(std::time::Duration::from_millis(40));
                }
                Err(e) => return Err(e),
            }
        }
        Err("the thumbnail database is busy".to_string())
    }
}

fn is_busy_message(error: &str) -> bool {
    error.contains("locked") || error.contains("busy")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_image(width: usize, height: usize) -> ColorImage {
        ColorImage::new(
            [width, height],
            vec![egui::Color32::from_rgb(200, 100, 50); width * height],
        )
    }

    #[test]
    fn thumb_cache_round_trip_uses_jpeg() {
        let dir = std::env::temp_dir().join(format!("bunnery_cache_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("thumbs.db");
        let _ = std::fs::remove_file(&path);
        let cache = ThumbCache::new(path.clone());
        let image = test_image(15, 11);
        cache
            .store("k", 10, 20, THUMB_CACHE_VERSION, 128, &image)
            .unwrap();
        let loaded = cache
            .load("k", 10, 20, THUMB_CACHE_VERSION, 128)
            .expect("cached thumbnail");
        assert_eq!(loaded.resolution(), [15, 11]);
        for pixel in loaded.pixels() {
            assert!((pixel.r() as i32 - 200).abs() <= 20);
            assert!((pixel.g() as i32 - 100).abs() <= 20);
            assert!((pixel.b() as i32 - 50).abs() <= 20);
        }
        let (version, data): (i64, Vec<u8>) = cache
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT version, data FROM thumbs WHERE key = 'k'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(version, THUMB_CACHE_VERSION as i64);
        assert!(data.starts_with(&[0xFF, 0xD8]));
        // A different size range or file state does not match.
        assert!(cache.load("k", 10, 20, THUMB_CACHE_VERSION, 256).is_none());
        assert!(cache.load("k", 11, 20, THUMB_CACHE_VERSION, 128).is_none());
        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_jpeg_keeps_encoded_bytes() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_cache_jpeg_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("thumbnails.db");
        let _ = std::fs::remove_file(&path);
        let cache = ThumbCache::new(path.clone());
        let image = test_image(15, 11);
        let mut rgb = Vec::new();
        for pixel in image.pixels() {
            rgb.extend_from_slice(&[pixel.r(), pixel.g(), pixel.b()]);
        }
        let rgb_image = RgbImage::from_raw(15, 11, rgb).unwrap();
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, THUMB_JPEG_QUALITY)
            .encode_image(&rgb_image)
            .unwrap();
        cache
            .store_jpeg("j", 10, 20, THUMB_CACHE_VERSION, 128, 15, 11, &jpeg)
            .unwrap();
        let loaded = cache
            .load("j", 10, 20, THUMB_CACHE_VERSION, 128)
            .expect("cached jpeg");
        assert_eq!(loaded.resolution(), [15, 11]);
        let stored: Vec<u8> = cache
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT data FROM thumbs WHERE key = 'j'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(stored, jpeg);
        assert!(
            cache
                .store_jpeg(
                    "bad",
                    10,
                    20,
                    THUMB_CACHE_VERSION,
                    128,
                    15,
                    11,
                    b"not a jpeg"
                )
                .is_err()
        );
        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_cache_removes_old_versions() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_cache_version_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("thumbnails.db");
        let _ = std::fs::remove_file(&path);
        let cache = ThumbCache::new(path.clone());
        let image = test_image(8, 8);
        cache
            .store("old", 10, 20, THUMB_CACHE_VERSION - 1, 128, &image)
            .unwrap();
        drop(cache);

        let cache = ThumbCache::new(path.clone());
        let count: i64 = cache
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM thumbs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
        assert!(
            cache
                .load("old", 10, 20, THUMB_CACHE_VERSION - 1, 128)
                .is_none()
        );
        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_removes_all_cached_thumbnails() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_cache_clear_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("thumbnails.db");
        let _ = std::fs::remove_file(&path);
        let cache = ThumbCache::new(path.clone());
        let image = test_image(4, 4);
        cache
            .store("k", 10, 20, THUMB_CACHE_VERSION, 128, &image)
            .unwrap();
        assert!(cache.load("k", 10, 20, THUMB_CACHE_VERSION, 128).is_some());

        cache.clear().unwrap();

        assert!(cache.load("k", 10, 20, THUMB_CACHE_VERSION, 128).is_none());
        cache
            .store("k", 10, 20, THUMB_CACHE_VERSION, 128, &image)
            .unwrap();
        assert!(cache.load("k", 10, 20, THUMB_CACHE_VERSION, 128).is_some());
        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_removes_deleted_and_stale_thumbnails() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_cache_prune_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("thumbnails.db");
        let _ = std::fs::remove_file(&path);
        let cache = ThumbCache::new(path.clone());
        let image = test_image(8, 8);
        // Two size buckets for the current file state stay cached.
        cache
            .store("keep", 10, 20, THUMB_CACHE_VERSION, 128, &image)
            .unwrap();
        cache
            .store("keep", 10, 20, THUMB_CACHE_VERSION, 256, &image)
            .unwrap();
        // Old file version and deleted files are removed.
        cache
            .store("keep", 11, 20, THUMB_CACHE_VERSION, 128, &image)
            .unwrap();
        cache
            .store("old", 10, 20, THUMB_CACHE_VERSION, 128, &image)
            .unwrap();
        cache
            .store("gone", 10, 20, THUMB_CACHE_VERSION, 128, &image)
            .unwrap();
        assert!(cache.cleanup_pending());
        let live = HashMap::from([("keep".to_string(), (10i64, 20u64))]);
        let (removed, _) = cache.prune(&live).unwrap();
        assert_eq!(removed, 3);
        assert!(
            cache
                .load("keep", 10, 20, THUMB_CACHE_VERSION, 128)
                .is_some()
        );
        assert!(
            cache
                .load("keep", 10, 20, THUMB_CACHE_VERSION, 256)
                .is_some()
        );
        assert!(
            cache
                .load("keep", 11, 20, THUMB_CACHE_VERSION, 128)
                .is_none()
        );
        assert!(
            cache
                .load("old", 10, 20, THUMB_CACHE_VERSION, 128)
                .is_none()
        );
        assert!(
            cache
                .load("gone", 10, 20, THUMB_CACHE_VERSION, 128)
                .is_none()
        );
        assert!(!cache.cleanup_pending());
        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_compacts_and_shrinks_database_file() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_cache_shrink_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("thumbnails.db");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(dir.join("thumbnails.db-wal"));
        let cache = ThumbCache::new(path.clone());
        let mut blob = vec![0xFF, 0xD8, 0xFF, 0xE0];
        blob.resize(20 * 1024, 0x5A);
        const STALE_ROWS: usize = 300;
        for i in 0..STALE_ROWS {
            cache
                .store_jpeg(
                    &format!("gone-{i:03}"),
                    10,
                    20,
                    THUMB_CACHE_VERSION,
                    128,
                    15,
                    11,
                    &blob,
                )
                .unwrap();
        }
        cache
            .store_jpeg("keep", 10, 20, THUMB_CACHE_VERSION, 128, 15, 11, &blob)
            .unwrap();
        // Close the first connection so the rows are in the main file.
        drop(cache);
        let cache = ThumbCache::new(path.clone());
        let size_before = std::fs::metadata(&path).unwrap().len();
        assert!(
            size_before > 4 * 1024 * 1024,
            "database before cleanup should hold the rows: {size_before} bytes"
        );
        let live = HashMap::from([("keep".to_string(), (10i64, 20u64))]);
        let (removed, vacuumed) = cache.prune(&live).unwrap();
        assert_eq!(removed, STALE_ROWS);
        assert!(vacuumed, "expected compaction after removing many rows");
        assert!(!cache.cleanup_pending());
        let remaining: i64 = cache
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT count(*) FROM thumbs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(remaining, 1, "only the live row should remain");
        let keep_count: i64 = cache
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM thumbs WHERE key = 'keep'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(keep_count, 1);
        let size_after = std::fs::metadata(&path).unwrap().len();
        assert!(
            size_after < size_before / 2,
            "database did not shrink enough: before {size_before}, after {size_after}"
        );
        drop(cache);
        let size_closed = std::fs::metadata(&path).unwrap().len();
        assert!(
            size_closed <= size_after,
            "database grew after close: before {size_after}, closed {size_closed}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_oversized_compressed_data() {
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(6));
        encoder
            .write_all(&vec![0u8; MAX_THUMB_BLOB_BYTES + 1])
            .unwrap();
        let bomb = encoder.finish().unwrap();
        assert!(decompress(&bomb).is_none());
    }

    #[test]
    fn rejects_corrupt_thumbnail_blob() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_cache_corrupt_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("thumbnails.db");
        let _ = std::fs::remove_file(&path);
        let cache = ThumbCache::new(path.clone());
        {
            let conn = cache.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO thumbs (key, modified, size, version, bucket, width, height, data)
                 VALUES ('bad', 10, 20, ?1, 128, 4, 4, ?2)",
                rusqlite::params![THUMB_CACHE_VERSION as i64, b"not a jpeg".as_slice()],
            )
            .unwrap();
        }
        assert!(
            cache
                .load("bad", 10, 20, THUMB_CACHE_VERSION, 128)
                .is_none()
        );
        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

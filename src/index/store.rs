use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, params};

use crate::model::Photo;
use crate::rating::Rating;

/// Bunnery's own index: a small SQLite database that caches the photo list.
/// It gives an instant gallery on startup and is the fallback index when the
/// Windows Search service is not available.
#[derive(Clone)]
pub struct Store {
    path: PathBuf,
}

/// Cached iCloud-style checksum for a local file. The size and modified time
/// make the cached checksum invalid when the file changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedLocalHash {
    pub size: u64,
    pub date_modified: i64,
    pub checksum: String,
}

impl Store {
    pub fn new(path: PathBuf) -> Self {
        let store = Self { path };
        if let Ok(conn) = store.open() {
            // Set WAL and the schema once, not on every query.
            let _: rusqlite::Result<String> =
                conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0));
            let _ = conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS photos (
                    key TEXT PRIMARY KEY,
                    path TEXT NOT NULL,
                    date_taken INTEGER NOT NULL,
                    date_modified INTEGER NOT NULL,
                    size INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS videos (
                    key TEXT PRIMARY KEY,
                    path TEXT NOT NULL,
                    date_taken INTEGER NOT NULL,
                    date_modified INTEGER NOT NULL,
                    size INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS ratings (
                    key TEXT PRIMARY KEY,
                    rating INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS cleared_ratings (
                    key TEXT PRIMARY KEY
                );
                CREATE TABLE IF NOT EXISTS libraries (
                    key TEXT PRIMARY KEY,
                    path TEXT NOT NULL,
                    kind TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS hidden (
                    key TEXT PRIMARY KEY
                );
                CREATE TABLE IF NOT EXISTS local_hashes (
                    key TEXT PRIMARY KEY,
                    size INTEGER NOT NULL,
                    date_modified INTEGER NOT NULL,
                    checksum TEXT NOT NULL
                );",
            );
            // Move favorites from the old table into the ratings table (100% = favorite).
            let has_old_favorites: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='favorites')",
                    [],
                    |row| row.get(0),
                )
                .unwrap_or(false);
            if has_old_favorites {
                let _ = conn.execute_batch(
                    "INSERT OR IGNORE INTO ratings (key, rating) SELECT key, 100 FROM favorites;
                     DROP TABLE favorites;",
                );
            }
        }
        store
    }

    fn open(&self) -> rusqlite::Result<Connection> {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(&self.path)?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(2500));
        let _ = conn.pragma_update(None, "synchronous", "NORMAL");
        Ok(conn)
    }

    pub fn load_all(&self) -> Vec<Photo> {
        match self.try_load_all() {
            Ok(photos) => photos,
            Err(e) => {
                crate::logging::warn(format!("could not read the index: {e}"));
                Vec::new()
            }
        }
    }

    fn try_load_all(&self) -> rusqlite::Result<Vec<Photo>> {
        self.load_table("photos")
    }

    pub fn load_videos(&self) -> Vec<Photo> {
        match self.load_table("videos") {
            Ok(videos) => videos,
            Err(e) => {
                crate::logging::warn(format!("could not read the video list: {e}"));
                Vec::new()
            }
        }
    }

    fn load_table(&self, table: &str) -> rusqlite::Result<Vec<Photo>> {
        let conn = self.open()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT path, date_taken, date_modified, size, width, height FROM {table}"
        ))?;
        let rows = stmt.query_map([], |row| {
            Ok(Photo {
                path: PathBuf::from(row.get::<_, String>(0)?),
                date_taken: row.get(1)?,
                date_modified: row.get(2)?,
                size: row.get::<_, i64>(3)? as u64,
                width: row.get::<_, i64>(4)? as u32,
                height: row.get::<_, i64>(5)? as u32,
            })
        })?;
        let mut photos = Vec::new();
        for row in rows {
            photos.push(row?);
        }
        Ok(photos)
    }

    /// Cached photos for a few paths, so an import or a new XCF file can
    /// reuse metadata without loading or cloning the whole photo list.
    pub fn cached_photos_for_paths(&self, paths: &[PathBuf]) -> HashMap<String, Photo> {
        let mut map = HashMap::new();
        let Ok(conn) = self.open() else {
            return map;
        };
        let Ok(mut stmt) = conn.prepare_cached(
            "SELECT path, date_taken, date_modified, size, width, height
             FROM photos WHERE key = ?1",
        ) else {
            return map;
        };
        for path in paths {
            let key = crate::util::path_key(path);
            if let Ok(photo) = stmt.query_row(params![&key], |row| {
                Ok(Photo {
                    path: PathBuf::from(row.get::<_, String>(0)?),
                    date_taken: row.get(1)?,
                    date_modified: row.get(2)?,
                    size: row.get::<_, i64>(3)? as u64,
                    width: row.get::<_, i64>(4)? as u32,
                    height: row.get::<_, i64>(5)? as u32,
                })
            }) {
                map.insert(key, photo);
            }
        }
        map
    }

    /// Replace the whole cached photo list in one transaction.
    pub fn replace_all(&self, photos: &[Photo]) -> rusqlite::Result<()> {
        self.replace_table("photos", photos)
    }

    /// Replace the whole cached video list in one transaction.
    pub fn replace_videos(&self, videos: &[Photo]) -> rusqlite::Result<()> {
        self.replace_table("videos", videos)
    }

    fn replace_table(&self, table: &str, photos: &[Photo]) -> rusqlite::Result<()> {
        let mut conn = self.open()?;
        let tx = conn.transaction()?;
        let mut existing: HashMap<String, (String, i64, i64, i64, i64, i64)> = HashMap::new();
        {
            let mut stmt = tx.prepare(&format!(
                "SELECT key, path, date_taken, date_modified, size, width, height FROM {table}"
            ))?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            })?;
            for row in rows {
                let row = row?;
                existing.insert(row.0, (row.1, row.2, row.3, row.4, row.5, row.6));
            }
        }
        let mut new_keys: HashSet<String> = HashSet::with_capacity(photos.len());
        let mut changed: Vec<(String, &Photo)> = Vec::new();
        for photo in photos {
            let key = photo.key();
            let path = photo.path.to_string_lossy();
            let same = existing.get(&key).is_some_and(
                |(old_path, date_taken, date_modified, size, width, height)| {
                    old_path.as_str() == path.as_ref()
                        && *date_taken == photo.date_taken
                        && *date_modified == photo.date_modified
                        && *size == photo.size as i64
                        && *width == photo.width as i64
                        && *height == photo.height as i64
                },
            );
            if !same {
                changed.push((key.clone(), photo));
            }
            new_keys.insert(key);
        }
        let deleted: Vec<String> = existing
            .keys()
            .filter(|key| !new_keys.contains(*key))
            .cloned()
            .collect();
        if changed.is_empty() && deleted.is_empty() {
            tx.commit()?;
            return Ok(());
        }
        {
            let mut delete = tx.prepare(&format!("DELETE FROM {table} WHERE key = ?1"))?;
            for key in &deleted {
                delete.execute(params![key])?;
            }
            let mut insert = tx.prepare(&format!(
                "INSERT OR REPLACE INTO {table} (key, path, date_taken, date_modified, size, width, height)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
            ))?;
            for (key, photo) in &changed {
                insert.execute(params![
                    key,
                    photo.path.to_string_lossy().into_owned(),
                    photo.date_taken,
                    photo.date_modified,
                    photo.size as i64,
                    photo.width as i64,
                    photo.height as i64,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// All stored ratings: cloud ratings, plus cached EXIF ratings for local photos.
    pub fn load_ratings(&self) -> HashMap<String, Rating> {
        let mut ratings = HashMap::new();
        let result = (|| -> rusqlite::Result<()> {
            let conn = self.open()?;
            let mut stmt = conn.prepare("SELECT key, rating FROM ratings")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (key, value) = row?;
                let rating = Rating::from_db(value);
                if rating != Rating::Unrated {
                    ratings.insert(key, rating);
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::logging::warn(format!("could not read ratings: {e}"));
        }
        ratings
    }

    /// Save EXIF ratings without changing ratings the user changed after the
    /// read started. Only keys whose stored value still matches `baseline` are
    /// updated, in one transaction.
    pub fn apply_exif_ratings(
        &self,
        baseline: &HashMap<String, Rating>,
        found: &[(String, Rating)],
    ) -> rusqlite::Result<()> {
        let mut conn = self.open()?;
        let tx = conn.transaction()?;
        {
            let mut read = tx.prepare("SELECT rating FROM ratings WHERE key = ?1")?;
            let mut insert =
                tx.prepare("INSERT OR REPLACE INTO ratings (key, rating) VALUES (?1, ?2)")?;
            let mut delete = tx.prepare("DELETE FROM ratings WHERE key = ?1")?;
            for (key, rating) in found {
                let current: Option<i64> =
                    read.query_row(params![key], |row| row.get(0)).optional()?;
                let current = current.map(Rating::from_db).unwrap_or(Rating::Unrated);
                let original = baseline.get(key).copied().unwrap_or(Rating::Unrated);
                if current != original || *rating == current {
                    continue;
                }
                match rating.to_db() {
                    Some(value) => {
                        insert.execute(params![key, value])?;
                    }
                    None => {
                        delete.execute(params![key])?;
                    }
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_rating(&self, key: &str, rating: Rating) {
        let result = (|| -> rusqlite::Result<()> {
            let conn = self.open()?;
            match rating.to_db() {
                Some(value) => {
                    conn.execute(
                        "INSERT OR REPLACE INTO ratings (key, rating) VALUES (?1, ?2)",
                        params![key, value],
                    )?;
                }
                None => {
                    conn.execute("DELETE FROM ratings WHERE key = ?1", params![key])?;
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::logging::warn(format!("could not save rating: {e}"));
        }
    }

    /// Keys of iCloud favorites the user removed in Bunnery. They stay hidden
    /// from Favorites without changing iCloud's own data.
    pub fn load_cleared(&self) -> HashSet<String> {
        let mut keys = HashSet::new();
        let result = (|| -> rusqlite::Result<()> {
            let conn = self.open()?;
            let mut stmt = conn.prepare("SELECT key FROM cleared_ratings")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            for row in rows {
                keys.insert(row?);
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::logging::warn(format!("could not read cleared favorites: {e}"));
        }
        keys
    }

    pub fn set_cleared(&self, key: &str, cleared: bool) {
        let result = (|| -> rusqlite::Result<()> {
            let conn = self.open()?;
            if cleared {
                conn.execute(
                    "INSERT OR IGNORE INTO cleared_ratings (key) VALUES (?1)",
                    params![key],
                )?;
            } else {
                conn.execute("DELETE FROM cleared_ratings WHERE key = ?1", params![key])?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::logging::warn(format!("could not save cleared favorite: {e}"));
        }
    }

    pub fn replace_cleared(&self, keys: &HashSet<String>) -> rusqlite::Result<()> {
        let mut conn = self.open()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM cleared_ratings", [])?;
        {
            let mut stmt = tx.prepare("INSERT OR IGNORE INTO cleared_ratings (key) VALUES (?1)")?;
            for key in keys {
                stmt.execute(params![key])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Keys of files removed from the gallery only. The files stay on disk
    /// and stay hidden after an index refresh.
    pub fn load_hidden(&self) -> HashSet<String> {
        let mut keys = HashSet::new();
        let result = (|| -> rusqlite::Result<()> {
            let conn = self.open()?;
            let mut stmt = conn.prepare("SELECT key FROM hidden")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            for row in rows {
                keys.insert(row?);
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::logging::warn(format!("could not read hidden items: {e}"));
        }
        keys
    }

    pub fn hide_keys(&self, keys: &[String]) -> rusqlite::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut conn = self.open()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare("INSERT OR IGNORE INTO hidden (key) VALUES (?1)")?;
            for key in keys {
                stmt.execute(params![key])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Remove indexed rows for files deleted from disk.
    pub fn remove_entries(&self, keys: &[String]) -> rusqlite::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut conn = self.open()?;
        let tx = conn.transaction()?;
        {
            let mut photos = tx.prepare("DELETE FROM photos WHERE key = ?1")?;
            let mut videos = tx.prepare("DELETE FROM videos WHERE key = ?1")?;
            for key in keys {
                photos.execute(params![key])?;
                videos.execute(params![key])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Library folders added by the user. The photo index reset keeps them.
    pub fn load_libraries(&self) -> Vec<crate::library::Library> {
        let mut libraries = Vec::new();
        let result = (|| -> rusqlite::Result<()> {
            let conn = self.open()?;
            let mut stmt = conn.prepare("SELECT path, kind FROM libraries ORDER BY path")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (path, kind) = row?;
                libraries.push(crate::library::Library {
                    path: PathBuf::from(path),
                    kind: crate::library::LibraryKind::from_key(&kind),
                });
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::logging::warn(format!("could not read libraries: {e}"));
        }
        libraries
    }

    pub fn add_library(&self, library: &crate::library::Library) -> rusqlite::Result<()> {
        let conn = self.open()?;
        conn.execute(
            "INSERT OR REPLACE INTO libraries (key, path, kind) VALUES (?1, ?2, ?3)",
            params![
                crate::util::path_key(&library.path),
                library.path.to_string_lossy().into_owned(),
                library.kind.key()
            ],
        )?;
        Ok(())
    }

    pub fn remove_library(&self, path: &std::path::Path) -> rusqlite::Result<()> {
        let conn = self.open()?;
        conn.execute(
            "DELETE FROM libraries WHERE key = ?1",
            params![crate::util::path_key(path)],
        )?;
        Ok(())
    }

    /// Remove the cached photo list, stored ratings and cleared favorites.
    /// Settings in the meta table stay, but the index source is cleared until
    /// the index is built again. Photo files are not touched.
    pub fn reset_content(&self) -> rusqlite::Result<()> {
        let mut conn = self.open()?;
        let tx = conn.transaction()?;
        tx.execute_batch(
            "DELETE FROM photos;
             DELETE FROM videos;
             DELETE FROM ratings;
             DELETE FROM cleared_ratings;
             DELETE FROM hidden;
             DELETE FROM meta WHERE key = 'last_source';",
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Cached iCloud-style checksums for local files, keyed by path key.
    pub fn load_local_hashes(&self) -> HashMap<String, CachedLocalHash> {
        let mut hashes = HashMap::new();
        let result = (|| -> rusqlite::Result<()> {
            let conn = self.open()?;
            let mut stmt =
                conn.prepare("SELECT key, size, date_modified, checksum FROM local_hashes")?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    CachedLocalHash {
                        size: row.get::<_, i64>(1)? as u64,
                        date_modified: row.get(2)?,
                        checksum: row.get(3)?,
                    },
                ))
            })?;
            for row in rows {
                let (key, hash) = row?;
                hashes.insert(key, hash);
            }
            Ok(())
        })();
        if let Err(e) = result {
            crate::logging::warn(format!("could not read local hashes: {e}"));
        }
        hashes
    }

    pub fn save_local_hashes(&self, entries: &[(String, CachedLocalHash)]) -> rusqlite::Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut conn = self.open()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO local_hashes (key, size, date_modified, checksum)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (key, hash) in entries {
                stmt.execute(params![
                    key,
                    hash.size as i64,
                    hash.date_modified,
                    hash.checksum,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Option<String> {
        let conn = self.open().ok()?;
        conn.query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![key],
            |row| row.get::<_, String>(0),
        )
        .ok()
    }

    pub fn set_meta(&self, key: &str, value: &str) {
        let result = (|| -> rusqlite::Result<()> {
            let conn = self.open()?;
            let current: Option<String> = conn
                .query_row(
                    "SELECT value FROM meta WHERE key = ?1",
                    params![key],
                    |row| row.get(0),
                )
                .optional()?;
            if current.as_deref() == Some(value) {
                return Ok(());
            }
            conn.execute(
                "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
                params![key, value],
            )?;
            Ok(())
        })();
        if let Err(e) = result {
            crate::logging::warn(format!("could not save index metadata: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_favorites_and_stores_ratings() {
        let dir = std::env::temp_dir().join(format!("bunnery_store_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.db");
        let _ = std::fs::remove_file(&path);
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE favorites (key TEXT PRIMARY KEY);
                 INSERT INTO favorites (key) VALUES ('cloud-key');",
            )
            .unwrap();
        }
        let store = Store::new(path.clone());
        let ratings = store.load_ratings();
        assert_eq!(ratings.get("cloud-key"), Some(&Rating::Favorite));
        {
            let conn = Connection::open(&path).unwrap();
            let old_exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='favorites')",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(!old_exists);
        }
        store.set_rating("cloud-key", Rating::Disliked);
        assert_eq!(
            store.load_ratings().get("cloud-key"),
            Some(&Rating::Disliked)
        );
        store.set_rating("cloud-key", Rating::Unrated);
        assert!(store.load_ratings().is_empty());

        // EXIF refresh updates stale keys but must not overwrite a rating the
        // user changed after the refresh read its baseline.
        store.set_rating("cloud-key", Rating::Favorite);
        let baseline = store.load_ratings();
        store.set_rating("cloud-key", Rating::Disliked);
        store
            .apply_exif_ratings(
                &baseline,
                &[
                    ("local-key".to_string(), Rating::Favorite),
                    ("cloud-key".to_string(), Rating::Unrated),
                ],
            )
            .unwrap();
        let loaded = store.load_ratings();
        assert_eq!(loaded.get("cloud-key"), Some(&Rating::Disliked));
        assert_eq!(loaded.get("local-key"), Some(&Rating::Favorite));
        let baseline = store.load_ratings();
        store
            .apply_exif_ratings(&baseline, &[("local-key".to_string(), Rating::Unrated)])
            .unwrap();
        assert!(!store.load_ratings().contains_key("local-key"));
        drop(store);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn saves_loads_and_removes_library_folders() {
        use crate::library::{Library, LibraryKind};
        let dir = std::env::temp_dir().join(format!(
            "bunnery_store_libraries_test_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.db");
        let _ = std::fs::remove_file(&path);
        let store = Store::new(path.clone());
        assert!(store.load_libraries().is_empty());

        let external = Library {
            path: PathBuf::from(r"E:\Photos"),
            kind: LibraryKind::External,
        };
        let network = Library {
            path: PathBuf::from(r"\\nas\share"),
            kind: LibraryKind::Network,
        };
        store.add_library(&external).unwrap();
        store.add_library(&network).unwrap();
        let loaded = store.load_libraries();
        assert_eq!(loaded.len(), 2);
        assert!(loaded.contains(&external));
        assert!(loaded.contains(&network));

        // Saving the same folder again keeps one row.
        store.add_library(&external).unwrap();
        assert_eq!(store.load_libraries().len(), 2);

        // Resetting the photo index keeps the libraries.
        store.reset_content().unwrap();
        assert_eq!(store.load_libraries().len(), 2);

        store.remove_library(&external.path).unwrap();
        let loaded = store.load_libraries();
        assert_eq!(loaded, vec![network]);
        // Removing a folder that is not saved does nothing.
        store.remove_library(&external.path).unwrap();
        assert_eq!(store.load_libraries().len(), 1);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_content_clears_lists_ratings_and_keeps_settings() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_store_reset_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("index.db");
        let _ = std::fs::remove_file(&path);
        let store = Store::new(path.clone());
        let photo = Photo {
            path: PathBuf::from("C:\\Pictures\\a.jpg"),
            date_taken: 1,
            date_modified: 2,
            size: 3,
            width: 4,
            height: 5,
        };
        store.replace_all(std::slice::from_ref(&photo)).unwrap();
        store.replace_videos(&[photo]).unwrap();
        store.set_rating("a", Rating::Favorite);
        store.set_cleared("b", true);
        store.set_meta("view_mode", "river");
        store.set_meta("last_source", "local_scan");

        store.reset_content().unwrap();

        assert!(store.load_all().is_empty());
        assert!(store.load_videos().is_empty());
        assert!(store.load_ratings().is_empty());
        assert!(store.load_cleared().is_empty());
        assert_eq!(store.get_meta("view_mode").as_deref(), Some("river"));
        assert!(store.get_meta("last_source").is_none());
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

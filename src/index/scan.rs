use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use walkdir::WalkDir;

use crate::library::key_is_under;
use crate::model::Photo;
use crate::util::{is_image_path, is_video_path, path_key};

/// Walk the pictures folders and collect GIMP XCF files. Windows Search does
/// not list XCF as a picture, so these are added to the index from disk.
pub fn scan_xcf_local(roots: &[PathBuf], cancel: &AtomicBool) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for root in roots {
        if cancel.load(Ordering::Relaxed) {
            break;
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
            if entry.file_type().is_file() && crate::util::is_xcf_path(entry.path()) {
                paths.push(entry.path().to_path_buf());
            }
        }
    }
    paths
}

/// True when the file metadata says the file is stored online only.
#[cfg(windows)]
fn metadata_is_online(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x4_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    meta.file_attributes()
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
}

#[cfg(not(windows))]
fn metadata_is_online(_meta: &std::fs::Metadata) -> bool {
    false
}

pub struct LocalScan {
    pub photos: Vec<Photo>,
    pub videos: Vec<Photo>,
    pub photos_changed: bool,
    pub videos_changed: bool,
    /// Path keys of new or changed photos that need fresh EXIF data.
    pub changed_photos: HashSet<String>,
    /// Path keys of cloud placeholders that are stored online only.
    pub online_photos: HashSet<String>,
}

/// Walk the pictures folders once for photos and videos. File metadata comes
/// from the directory entry, which is fast on Windows, so unchanged files
/// reuse their cached metadata and only new or changed photos are probed.
pub fn scan_local_all(
    roots: &[PathBuf],
    cached_photos: &HashMap<String, Photo>,
    cached_videos: &HashMap<String, Photo>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(usize),
) -> LocalScan {
    let mut photos: Vec<Photo> = Vec::new();
    let mut videos: Vec<Photo> = Vec::new();
    let mut photo_hits = 0usize;
    let mut video_hits = 0usize;
    let mut photos_changed = false;
    let mut videos_changed = false;
    let mut changed_photos: HashSet<String> = HashSet::new();
    let mut online_photos: HashSet<String> = HashSet::new();
    let mut stack: Vec<PathBuf> = roots.iter().filter(|root| root.is_dir()).cloned().collect();
    // An unavailable library root (for example an unplugged drive or an
    // offline network share) keeps its cached entries. The photos stay in the
    // gallery and keep using their cached thumbnails.
    let active_roots: Vec<&PathBuf> = roots.iter().filter(|root| root.is_dir()).collect();
    let mut preserved_photos: HashSet<String> = HashSet::new();
    let mut preserved_videos: HashSet<String> = HashSet::new();
    for root in roots.iter().filter(|root| !root.is_dir()) {
        for (key, photo) in cached_photos {
            if key_is_under(key, root)
                && !active_roots.iter().any(|active| key_is_under(key, active))
                && preserved_photos.insert(key.clone())
            {
                photo_hits += 1;
                photos.push(photo.clone());
            }
        }
        for (key, video) in cached_videos {
            if key_is_under(key, root)
                && !active_roots.iter().any(|active| key_is_under(key, active))
                && preserved_videos.insert(key.clone())
            {
                video_hits += 1;
                videos.push(video.clone());
            }
        }
    }
    let mut last_report = 0usize;

    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                let name = entry.file_name();
                let text = name.to_string_lossy();
                if text.starts_with('.')
                    || text.eq_ignore_ascii_case("$RECYCLE.BIN")
                    || text.eq_ignore_ascii_case("System Volume Information")
                {
                    continue;
                }
                stack.push(entry.path());
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let path = entry.path();
            let is_image = is_image_path(&path);
            let is_video = !is_image && is_video_path(&path);
            if !is_image && !is_video {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let size = meta.len();
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            let key = path_key(&path);
            if is_image {
                if !preserved_photos.insert(key.clone()) {
                    continue;
                }
                let online = metadata_is_online(&meta);
                if online {
                    online_photos.insert(key.clone());
                }
                let photo = match cached_photos.get(&key) {
                    Some(prev)
                        if prev.size == size
                            && prev.date_modified == modified
                            && !(prev.width == 0 && prev.height == 0 && !online) =>
                    {
                        photo_hits += 1;
                        Photo {
                            path,
                            date_taken: prev.date_taken,
                            date_modified: prev.date_modified,
                            size: prev.size,
                            width: prev.width,
                            height: prev.height,
                        }
                    }
                    // Do not open online-only cloud files while indexing: reading
                    // them would download the whole photo.
                    _ if online => {
                        photos_changed = true;
                        changed_photos.insert(key.clone());
                        Photo {
                            path,
                            date_taken: 0,
                            date_modified: modified,
                            size,
                            width: 0,
                            height: 0,
                        }
                    }
                    _ => {
                        photos_changed = true;
                        changed_photos.insert(key.clone());
                        probe(&path, modified, size)
                    }
                };
                photos.push(photo);
                if photos.len() >= last_report + 50 {
                    last_report = photos.len();
                    on_progress(photos.len());
                }
            } else {
                if !preserved_videos.insert(key.clone()) {
                    continue;
                }
                let video = match cached_videos.get(&key) {
                    Some(prev) if prev.size == size && prev.date_modified == modified => {
                        video_hits += 1;
                        Photo {
                            path,
                            date_taken: prev.date_taken,
                            date_modified: prev.date_modified,
                            size: prev.size,
                            width: prev.width,
                            height: prev.height,
                        }
                    }
                    _ => {
                        videos_changed = true;
                        Photo {
                            path,
                            date_taken: 0,
                            date_modified: modified,
                            size,
                            width: 0,
                            height: 0,
                        }
                    }
                };
                videos.push(video);
            }
        }
    }
    // A cached file that was not seen was deleted.
    if photo_hits != cached_photos.len() {
        photos_changed = true;
    }
    if video_hits != cached_videos.len() {
        videos_changed = true;
    }
    on_progress(photos.len());
    LocalScan {
        photos,
        videos,
        photos_changed,
        videos_changed,
        changed_photos,
        online_photos,
    }
}

/// Read metadata for specific files (photos and videos) from disk. Used for
/// imported files that the Windows Search index may not have seen yet.
/// Cached entries with the same size and modification time are reused.
pub fn scan_paths(paths: &[PathBuf], cached: &HashMap<String, Photo>) -> (Vec<Photo>, Vec<Photo>) {
    let mut photos = Vec::new();
    let mut videos = Vec::new();
    for path in paths {
        let Ok(meta) = std::fs::metadata(path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let size = meta.len();
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        if is_image_path(path) {
            let key = path_key(path);
            let photo = match cached.get(&key) {
                Some(prev) if prev.size == size && prev.date_modified == modified => Photo {
                    path: path.clone(),
                    ..prev.clone()
                },
                _ if crate::cloud::is_online_only(path) => Photo {
                    path: path.clone(),
                    date_taken: 0,
                    date_modified: modified,
                    size,
                    width: 0,
                    height: 0,
                },
                _ => probe(path, modified, size),
            };
            photos.push(photo);
        } else if is_video_path(path) {
            videos.push(Photo {
                path: path.clone(),
                date_taken: 0,
                date_modified: modified,
                size,
                width: 0,
                height: 0,
            });
        }
    }
    (photos, videos)
}

/// Read what we can about a photo from its header.
fn probe(path: &Path, modified: i64, size: u64) -> Photo {
    let (width, height) = match image::image_dimensions(path) {
        Ok(dimensions) => dimensions,
        Err(_) => crate::winimage::image_dimensions(path)
            .or_else(|| crate::psd::image_dimensions(path))
            .or_else(|| crate::xcf::image_dimensions(path))
            .unwrap_or((0, 0)),
    };
    let date_taken = exif_date_taken(path).unwrap_or(0);
    Photo {
        path: path.to_path_buf(),
        date_taken,
        date_modified: modified,
        size,
        width,
        height,
    }
}

/// EXIF capture time (DateTimeOriginal, then DateTimeDigitized, then DateTime)
/// converted from camera local time to Unix milliseconds.
fn exif_date_taken(path: &Path) -> Option<i64> {
    use chrono::Datelike;

    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let exif = exif::Reader::new().read_from_container(&mut reader).ok()?;
    let field = exif
        .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
        .or_else(|| exif.get_field(exif::Tag::DateTimeDigitized, exif::In::PRIMARY))
        .or_else(|| exif.get_field(exif::Tag::DateTime, exif::In::PRIMARY))?;
    let exif::Value::Ascii(values) = &field.value else {
        return None;
    };
    let raw = values.first()?;
    let text = String::from_utf8_lossy(raw);
    // Some cameras write '-' or '/' in the date part.
    let normalized: String = text
        .trim()
        .chars()
        .take(19)
        .map(|c| if c == '-' || c == '/' { ':' } else { c })
        .collect();
    let naive = chrono::NaiveDateTime::parse_from_str(&normalized, "%Y:%m:%d %H:%M:%S").ok()?;
    if naive.year() < 1900 || naive.year() > 2200 {
        return None;
    }
    naive
        .and_local_timezone(chrono::Local)
        .single()
        .map(|dt| dt.timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn scan_local_all_reuses_cached_photo_and_video_metadata() {
        let dir = std::env::temp_dir().join(format!(
            "bunnery_scan_local_all_test_{}",
            std::process::id()
        ));
        let nested = dir.join("trip");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&nested).unwrap();
        let image = nested.join("photo.png");
        let video = nested.join("clip.mp4");
        image::RgbImage::new(4, 3).save(&image).unwrap();
        std::fs::write(&video, b"not a real video").unwrap();
        let cancel = AtomicBool::new(false);
        let first = scan_local_all(
            std::slice::from_ref(&dir),
            &HashMap::new(),
            &HashMap::new(),
            &cancel,
            &mut |_| {},
        );
        assert_eq!(first.photos.len(), 1);
        assert_eq!(first.videos.len(), 1);
        assert_eq!((first.photos[0].width, first.photos[0].height), (4, 3));
        assert!(first.photos_changed);
        assert!(first.videos_changed);

        // Cached metadata is reused when the file state matches.
        let mut cached_photos: HashMap<String, Photo> =
            first.photos.iter().map(|p| (p.key(), p.clone())).collect();
        cached_photos.get_mut(&first.photos[0].key()).unwrap().width = 99;
        let cached_videos: HashMap<String, Photo> =
            first.videos.iter().map(|p| (p.key(), p.clone())).collect();
        let second = scan_local_all(
            std::slice::from_ref(&dir),
            &cached_photos,
            &cached_videos,
            &cancel,
            &mut |_| {},
        );
        assert_eq!(second.photos.len(), 1);
        assert_eq!(second.photos[0].width, 99);
        assert_eq!(second.videos.len(), 1);
        assert!(!second.photos_changed);
        assert!(!second.videos_changed);

        // A cached placeholder (zero dimensions) is probed again once local.
        let mut placeholder = cached_photos.clone();
        let entry = placeholder.get_mut(&first.photos[0].key()).unwrap();
        entry.width = 0;
        entry.height = 0;
        let third = scan_local_all(
            std::slice::from_ref(&dir),
            &placeholder,
            &cached_videos,
            &cancel,
            &mut |_| {},
        );
        assert_eq!((third.photos[0].width, third.photos[0].height), (4, 3));
        assert!(third.photos_changed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_local_all_keeps_cached_entries_for_unavailable_library_root() {
        let dir = std::env::temp_dir().join(format!(
            "bunnery_missing_library_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let missing_root = dir.join("flash drive");
        let photo_path = missing_root.join("trip.jpg");
        let video_path = missing_root.join("clip.mp4");
        let photo = Photo {
            path: photo_path.clone(),
            date_taken: 10,
            date_modified: 20,
            size: 30,
            width: 4,
            height: 3,
        };
        let video = Photo {
            path: video_path.clone(),
            date_taken: 10,
            date_modified: 20,
            size: 30,
            width: 0,
            height: 0,
        };
        let cached_photos = HashMap::from([(path_key(&photo_path), photo.clone())]);
        let cached_videos = HashMap::from([(path_key(&video_path), video.clone())]);
        let cancel = AtomicBool::new(false);
        let scan = scan_local_all(
            std::slice::from_ref(&missing_root),
            &cached_photos,
            &cached_videos,
            &cancel,
            &mut |_| {},
        );
        assert_eq!(scan.photos.len(), 1);
        assert_eq!(scan.photos[0].path, photo.path);
        assert_eq!((scan.photos[0].width, scan.photos[0].height), (4, 3));
        assert_eq!(scan.videos.len(), 1);
        assert_eq!(scan.videos[0].path, video.path);
        assert!(!scan.photos_changed);
        assert!(!scan.videos_changed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_paths_reads_imported_images_and_videos() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_scan_paths_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let image = dir.join("photo.png");
        let video = dir.join("clip.mp4");
        let notes = dir.join("notes.txt");
        image::RgbImage::new(5, 2).save(&image).unwrap();
        std::fs::write(&video, b"not a real video").unwrap();
        std::fs::write(&notes, b"not a photo").unwrap();

        let (photos, videos) = scan_paths(&[image.clone(), video.clone(), notes], &HashMap::new());
        assert_eq!(photos.len(), 1);
        assert_eq!(photos[0].path, image);
        assert_eq!((photos[0].width, photos[0].height), (5, 2));
        assert_eq!(videos.len(), 1);
        assert_eq!(videos[0].path, video);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

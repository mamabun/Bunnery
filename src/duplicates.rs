//! Find cloud and local files with exactly the same bytes so the gallery can
//! show them as one item. The local copy is kept as the preferred item.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use base64::Engine as _;
use sha1::{Digest, Sha1};

use crate::cloud::{self, CloudProvider};
use crate::icloud::IcloudHash;
use crate::index::store::{CachedLocalHash, Store};
use crate::model::Photo;

/// One group of identical files that has at least one local copy and at least
/// one cloud copy. Keys are normalized path keys.
#[derive(Clone, Debug)]
pub struct DuplicateGroup {
    /// Local member keys. The first one is the preferred local file.
    pub local_keys: Vec<String>,
    /// Cloud member keys.
    pub cloud_keys: Vec<String>,
    /// Cloud service shared by the cloud members, or `Other` when they differ.
    pub provider: CloudProvider,
}

impl DuplicateGroup {
    pub fn all_keys(&self) -> impl Iterator<Item = &String> {
        self.local_keys.iter().chain(self.cloud_keys.iter())
    }
}

/// Lookup table for duplicate groups. Every member key maps to the preferred
/// local key of its group.
#[derive(Clone, Debug, Default)]
pub struct DuplicateIndex {
    canonical: HashMap<String, String>,
    groups: HashMap<String, DuplicateGroup>,
}

impl DuplicateIndex {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub fn len(&self) -> usize {
        self.groups.len()
    }

    /// Preferred local key for a member key, or the same key when ungrouped.
    pub fn canonical_key<'a>(&'a self, key: &'a str) -> &'a str {
        self.canonical.get(key).map(String::as_str).unwrap_or(key)
    }

    pub fn is_canonical(&self, key: &str) -> bool {
        self.groups.contains_key(key)
    }

    /// Group that contains this key, for either a local or cloud member.
    pub fn group_for_key(&self, key: &str) -> Option<&DuplicateGroup> {
        self.canonical
            .get(key)
            .and_then(|canonical| self.groups.get(canonical))
    }

    /// Drop members that are no longer in the gallery. A group without both
    /// a local and a cloud member is dissolved.
    pub fn retain_present(&mut self, present: &HashSet<String>) {
        if self.groups.is_empty() {
            return;
        }
        let old_groups = std::mem::take(&mut self.groups);
        self.canonical.clear();
        for group in old_groups.into_values() {
            let local_keys: Vec<String> = group
                .local_keys
                .into_iter()
                .filter(|key| present.contains(key))
                .collect();
            let cloud_keys: Vec<String> = group
                .cloud_keys
                .into_iter()
                .filter(|key| present.contains(key))
                .collect();
            if local_keys.is_empty() || cloud_keys.is_empty() {
                continue;
            }
            let canonical = local_keys[0].clone();
            for key in local_keys.iter().chain(cloud_keys.iter()) {
                self.canonical.insert(key.clone(), canonical.clone());
            }
            self.groups.insert(
                canonical,
                DuplicateGroup {
                    local_keys,
                    cloud_keys,
                    provider: group.provider,
                },
            );
        }
    }
}

struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(size: usize) -> Self {
        Self {
            parent: (0..size).collect(),
        }
    }

    fn find(&mut self, mut item: usize) -> usize {
        while self.parent[item] != item {
            self.parent[item] = self.parent[self.parent[item]];
            item = self.parent[item];
        }
        item
    }

    fn union(&mut self, a: usize, b: usize) {
        let root_a = self.find(a);
        let root_b = self.find(b);
        if root_a != root_b {
            self.parent[root_b] = root_a;
        }
    }
}

const ICLOUD_CHECKSUM_SALT: &[u8] = b"com.apple.XattrObjectSalt\0com.apple.DataObjectSalt\0";

/// Match key for a file name. Matching ignores case, extension, and an
/// appended `_original` (also `_Original`) suffix.
fn normalized_name(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?.to_lowercase();
    let base = stem.strip_suffix("_original").unwrap_or(&stem);
    Some(if base.is_empty() {
        stem
    } else {
        base.to_string()
    })
}

struct IcloudCandidate {
    index: usize,
    checksum: String,
}

/// Compute iCloud's original-file checksum for a local file. It is base64 of
/// byte `0x01` followed by SHA-1 of the iCloud salt and the file bytes.
fn icloud_checksum(path: &Path, cancel: &AtomicBool) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut hasher = Sha1::new();
    hasher.update(ICLOUD_CHECKSUM_SALT);
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut buffer = [0u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let len = read_chunk(&mut reader, &mut buffer).ok()?;
        if len == 0 {
            break;
        }
        hasher.update(&buffer[..len]);
    }
    let digest = hasher.finalize();
    let mut checksum = [0u8; 21];
    checksum[0] = 0x01;
    checksum[1..].copy_from_slice(&digest);
    Some(base64::engine::general_purpose::STANDARD.encode(checksum))
}

/// Find identical cloud/local pairs in photos and videos. iCloud copies use
/// the checksum stored in iCloud's database, so online-only files can be
/// grouped without downloading them. Local files are checked in this order:
/// normalized name, size, then salted SHA-1 checksum. Other cloud providers
/// are compared byte for byte when they are available offline.
pub fn find_duplicates(
    photos: &[Photo],
    videos: &[Photo],
    icloud_hashes: &HashMap<String, IcloudHash>,
    store: &Store,
    cancel: &AtomicBool,
) -> DuplicateIndex {
    let started = std::time::Instant::now();
    let items: Vec<&Photo> = photos.iter().chain(videos.iter()).collect();
    let mut local_by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut cloud_by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut icloud_by_key: HashMap<(String, u64), Vec<IcloudCandidate>> = HashMap::new();
    let mut providers: Vec<Option<CloudProvider>> = Vec::with_capacity(items.len());
    let mut skipped_online = 0usize;
    let mut icloud_hash_count = 0usize;

    for (index, photo) in items.iter().enumerate() {
        let provider = cloud::provider_for(&photo.path);
        providers.push(provider);
        if provider == Some(CloudProvider::ICloud)
            && let Some(info) = icloud_hashes.get(&photo.key())
            && info.size > 0
            && !info.checksum.is_empty()
        {
            if let Some(name) = normalized_name(&photo.path) {
                icloud_by_key
                    .entry((name, info.size))
                    .or_default()
                    .push(IcloudCandidate {
                        index,
                        checksum: info.checksum.clone(),
                    });
            }
            icloud_hash_count += 1;
            continue;
        }
        if photo.size == 0 {
            continue;
        }
        match provider {
            None => {
                local_by_size.entry(photo.size).or_default().push(index);
            }
            Some(_) => {
                if cloud::is_online_only(&photo.path) {
                    skipped_online += 1;
                    continue;
                }
                cloud_by_size.entry(photo.size).or_default().push(index);
            }
        }
    }

    let mut union = UnionFind::new(items.len());
    let mut cached_hashes = store.load_local_hashes();
    let mut dirty_hashes: Vec<(String, CachedLocalHash)> = Vec::new();
    let mut local_hashed = 0usize;
    let mut local_from_cache = 0usize;
    for (local_index, photo) in items.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            flush_local_hashes(store, &mut dirty_hashes);
            return DuplicateIndex::default();
        }
        if providers[local_index].is_some() || photo.size == 0 {
            continue;
        }
        let Some(name) = normalized_name(&photo.path) else {
            continue;
        };
        let Some(cloud_candidates) = icloud_by_key.get(&(name, photo.size)) else {
            continue;
        };
        let key = photo.key();
        let cached = cached_hashes
            .get(&key)
            .filter(|entry| entry.size == photo.size && entry.date_modified == photo.date_modified)
            .map(|entry| entry.checksum.clone());
        let checksum = if let Some(checksum) = cached {
            local_from_cache += 1;
            checksum
        } else {
            let Some(checksum) = icloud_checksum(&photo.path, cancel) else {
                if cancel.load(Ordering::Relaxed) {
                    flush_local_hashes(store, &mut dirty_hashes);
                    return DuplicateIndex::default();
                }
                continue;
            };
            local_hashed += 1;
            let entry = CachedLocalHash {
                size: photo.size,
                date_modified: photo.date_modified,
                checksum: checksum.clone(),
            };
            cached_hashes.insert(key.clone(), entry.clone());
            dirty_hashes.push((key, entry));
            if dirty_hashes.len() >= 256 {
                flush_local_hashes(store, &mut dirty_hashes);
            }
            checksum
        };
        for candidate in cloud_candidates {
            if candidate.checksum == checksum {
                union.union(local_index, candidate.index);
            }
        }
    }
    flush_local_hashes(store, &mut dirty_hashes);
    for (size, cloud_indices) in &cloud_by_size {
        let Some(local_indices) = local_by_size.get(size) else {
            continue;
        };
        for &cloud_index in cloud_indices {
            if cancel.load(Ordering::Relaxed) {
                return DuplicateIndex::default();
            }
            for &local_index in local_indices {
                if cancel.load(Ordering::Relaxed) {
                    return DuplicateIndex::default();
                }
                if union.find(cloud_index) == union.find(local_index) {
                    continue;
                }
                if files_equal(&items[cloud_index].path, &items[local_index].path) {
                    union.union(cloud_index, local_index);
                }
            }
        }
    }

    let mut components: HashMap<usize, Vec<usize>> = HashMap::new();
    for index in 0..items.len() {
        let root = union.find(index);
        components.entry(root).or_default().push(index);
    }
    let mut matched = Vec::new();
    for members in components.into_values() {
        if members.len() < 2 {
            continue;
        }
        let mut local_keys: Vec<String> = Vec::new();
        let mut cloud_keys: Vec<String> = Vec::new();
        let mut group_provider: Option<CloudProvider> = None;
        let mut mixed_providers = false;
        for member in members {
            let photo = items[member];
            let key = photo.key();
            match providers[member] {
                None => local_keys.push(key),
                Some(provider) => {
                    cloud_keys.push(key);
                    match group_provider {
                        None => group_provider = Some(provider),
                        Some(existing) if existing != provider => mixed_providers = true,
                        _ => {}
                    }
                }
            }
        }
        if local_keys.is_empty() || cloud_keys.is_empty() {
            continue;
        }
        local_keys.sort();
        cloud_keys.sort();
        let provider = if mixed_providers {
            CloudProvider::Other
        } else {
            group_provider.unwrap_or(CloudProvider::Other)
        };
        matched.push((local_keys, cloud_keys, provider));
    }

    let mut index = DuplicateIndex::default();
    for (local_keys, cloud_keys, provider) in matched {
        if local_keys.is_empty() || cloud_keys.is_empty() {
            continue;
        }
        let canonical = local_keys[0].clone();
        for key in local_keys.iter().chain(cloud_keys.iter()) {
            index.canonical.insert(key.clone(), canonical.clone());
        }
        index.groups.insert(
            canonical,
            DuplicateGroup {
                local_keys,
                cloud_keys,
                provider,
            },
        );
    }
    if !index.is_empty() {
        crate::logging::info(format!(
            "identical files: grouped {} cloud/local duplicate group(s) in {} ms ({} iCloud hashes used, {} local files hashed, {} from cache, {} online-only cloud file(s) skipped)",
            index.len(),
            started.elapsed().as_millis(),
            icloud_hash_count,
            local_hashed,
            local_from_cache,
            skipped_online
        ));
    }
    index
}

fn flush_local_hashes(store: &Store, dirty: &mut Vec<(String, CachedLocalHash)>) {
    if dirty.is_empty() {
        return;
    }
    if let Err(e) = store.save_local_hashes(dirty) {
        crate::logging::warn(format!("could not save local file hashes: {e}"));
    }
    dirty.clear();
}

fn files_equal(first: &std::path::Path, second: &std::path::Path) -> bool {
    let Ok(first_file) = File::open(first) else {
        return false;
    };
    let Ok(second_file) = File::open(second) else {
        return false;
    };
    let Ok(first_meta) = first_file.metadata() else {
        return false;
    };
    let Ok(second_meta) = second_file.metadata() else {
        return false;
    };
    if first_meta.len() != second_meta.len() {
        return false;
    }
    let mut first_reader = BufReader::with_capacity(64 * 1024, first_file);
    let mut second_reader = BufReader::with_capacity(64 * 1024, second_file);
    let mut first_buffer = [0u8; 64 * 1024];
    let mut second_buffer = [0u8; 64 * 1024];
    loop {
        let first_len = match read_chunk(&mut first_reader, &mut first_buffer) {
            Ok(len) => len,
            Err(_) => return false,
        };
        let second_len = match read_chunk(&mut second_reader, &mut second_buffer) {
            Ok(len) => len,
            Err(_) => return false,
        };
        if first_len != second_len {
            return false;
        }
        if first_len == 0 {
            return true;
        }
        if first_buffer[..first_len] != second_buffer[..second_len] {
            return false;
        }
    }
}

fn read_chunk(reader: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0usize;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn photo_with_modified(path: &std::path::Path, size: u64, date_modified: i64) -> Photo {
        Photo {
            path: path.to_path_buf(),
            date_taken: 0,
            date_modified,
            size,
            width: 1,
            height: 1,
        }
    }

    fn photo(path: &std::path::Path, size: u64) -> Photo {
        photo_with_modified(path, size, 1)
    }

    #[test]
    fn groups_identical_cloud_and_local_files_with_local_first() {
        let dir = std::env::temp_dir().join(format!("bunnery_duplicates_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cloud_dir = dir.join("OneDrive").join("Photos");
        let local_dir = dir.join("Pictures");
        std::fs::create_dir_all(&cloud_dir).unwrap();
        std::fs::create_dir_all(&local_dir).unwrap();

        let cloud_same = cloud_dir.join("same.jpg");
        let local_same = local_dir.join("same.jpg");
        std::fs::write(&cloud_same, b"identical bytes").unwrap();
        std::fs::write(&local_same, b"identical bytes").unwrap();

        let cloud_diff = cloud_dir.join("diff.jpg");
        let local_diff = local_dir.join("diff.jpg");
        std::fs::write(&cloud_diff, b"different bytes!").unwrap();
        std::fs::write(&local_diff, b"other same size!").unwrap();

        let cloud_only = cloud_dir.join("only.jpg");
        std::fs::write(&cloud_only, b"cloud only").unwrap();
        let local_only = local_dir.join("local.jpg");
        std::fs::write(&local_only, b"local only").unwrap();

        let photos = vec![
            photo(&cloud_same, 15),
            photo(&local_same, 15),
            photo(&cloud_diff, 16),
            photo(&local_diff, 16),
            photo(&cloud_only, 10),
            photo(&local_only, 10),
        ];
        let cancel = AtomicBool::new(false);
        let store = Store::new(dir.join("index.db"));
        let index = find_duplicates(&photos, &[], &HashMap::new(), &store, &cancel);
        assert_eq!(index.len(), 1);
        let cloud_key = photos[0].key();
        let local_key = photos[1].key();
        assert_eq!(index.canonical_key(&cloud_key), local_key);
        assert_eq!(index.canonical_key(&local_key), local_key);
        let group = index.group_for_key(&cloud_key).expect("cloud group");
        assert_eq!(group.local_keys, vec![local_key.clone()]);
        assert_eq!(group.cloud_keys, vec![cloud_key.clone()]);
        assert_eq!(group.provider, CloudProvider::OneDrive);
        assert!(index.group_for_key(&photos[2].key()).is_none());
        assert!(index.group_for_key(&photos[4].key()).is_none());

        let mut reduced = index.clone();
        let mut present: HashSet<String> = photos.iter().map(Photo::key).collect();
        present.remove(&local_key);
        reduced.retain_present(&present);
        assert!(reduced.is_empty());
        assert!(reduced.group_for_key(&cloud_key).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn groups_multiple_copies_and_compares_videos() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_duplicates_multi_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cloud_dir = dir.join("Dropbox");
        let local_dir = dir.join("Pictures");
        std::fs::create_dir_all(&cloud_dir).unwrap();
        std::fs::create_dir_all(&local_dir).unwrap();
        let cloud_a = cloud_dir.join("a.mp4");
        let local_a = local_dir.join("a.mp4");
        let local_b = local_dir.join("b.mp4");
        let cloud_b = cloud_dir.join("b.mp4");
        for path in [&cloud_a, &local_a, &local_b, &cloud_b] {
            std::fs::write(path, vec![7u8; 200_000]).unwrap();
        }
        let videos = vec![
            photo(&cloud_a, 200_000),
            photo(&local_a, 200_000),
            photo(&local_b, 200_000),
            photo(&cloud_b, 200_000),
        ];
        let store = Store::new(dir.join("index.db"));
        let index = find_duplicates(
            &[],
            &videos,
            &HashMap::new(),
            &store,
            &AtomicBool::new(false),
        );
        assert_eq!(index.len(), 1);
        let group = index.group_for_key(&videos[0].key()).expect("video group");
        assert_eq!(group.local_keys.len(), 2);
        assert_eq!(group.cloud_keys.len(), 2);
        assert_eq!(group.provider, CloudProvider::Dropbox);
        let cloud_a_key = videos[0].key();
        let local_a_key = videos[1].key();
        let local_b_key = videos[2].key();
        let cloud_b_key = videos[3].key();
        let canonical = index.canonical_key(&cloud_a_key);
        assert_eq!(canonical, index.canonical_key(&local_b_key));
        assert_eq!(canonical, local_a_key);

        let mut reduced = index.clone();
        let mut present: HashSet<String> = videos.iter().map(Photo::key).collect();
        present.remove(&cloud_b_key);
        reduced.retain_present(&present);
        assert_eq!(reduced.len(), 1);
        let group = reduced.group_for_key(&cloud_a_key).expect("group remains");
        assert_eq!(group.cloud_keys.len(), 1);
        present.remove(&cloud_a_key);
        reduced.retain_present(&present);
        assert!(reduced.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalized_name_ignores_case_extension_and_original_suffix() {
        let key = |path: &str| normalized_name(std::path::Path::new(path));
        assert_eq!(key("C:/iCloud/Photo.jpg").as_deref(), Some("photo"));
        assert_eq!(
            key("C:/Pictures/photo_Original.JPG").as_deref(),
            Some("photo")
        );
        assert_eq!(
            key("C:/Pictures/photo_original.jpeg").as_deref(),
            Some("photo")
        );
        assert_eq!(key("C:/Pictures/PHOTO.png").as_deref(), Some("photo"));
        assert_eq!(key("C:/Pictures/other.jpg").as_deref(), Some("other"));
    }

    #[test]
    fn icloud_checksum_matches_salted_sha1() {
        let dir = std::env::temp_dir().join(format!(
            "bunnery_duplicates_checksum_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hello.jpg");
        std::fs::write(&file, b"hello").unwrap();
        assert_eq!(
            icloud_checksum(&file, &AtomicBool::new(false)).as_deref(),
            Some("AcW96XzA8CMFcrVWfJyAAy8aWWE6")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn groups_online_only_icloud_photo_using_stored_hash() {
        let dir = std::env::temp_dir().join(format!(
            "bunnery_duplicates_cloudhash_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let cloud_dir = dir.join("iCloud Photos").join("Photos");
        let local_dir = dir.join("Pictures");
        std::fs::create_dir_all(&cloud_dir).unwrap();
        std::fs::create_dir_all(&local_dir).unwrap();
        let cloud_file = cloud_dir.join("Photo_Original.JPG");
        let local_same = local_dir.join("photo.jpeg");
        let local_other = local_dir.join("other.jpg");
        let local_wrong_size = local_dir.join("photo_Original.png");
        std::fs::write(&local_same, b"hello").unwrap();
        std::fs::write(&local_other, b"hello").unwrap();
        std::fs::write(&local_wrong_size, b"hi").unwrap();
        // The cloud placeholder file is not on disk. The stored iCloud hash
        // and size must still be enough to group it.
        assert!(!cloud_file.exists());
        let cloud = photo(&cloud_file, 0);
        let local_same = photo(&local_same, 5);
        let local_other = photo(&local_other, 5);
        let local_wrong_size = photo(&local_wrong_size, 2);
        let mut hashes = HashMap::new();
        hashes.insert(
            cloud.key(),
            IcloudHash {
                size: 5,
                checksum: "AcW96XzA8CMFcrVWfJyAAy8aWWE6".to_string(),
            },
        );
        let photos = vec![
            cloud.clone(),
            local_same.clone(),
            local_other,
            local_wrong_size,
        ];
        let store = Store::new(dir.join("index.db"));
        let cancel = AtomicBool::new(false);
        let index = find_duplicates(&photos, &[], &hashes, &store, &cancel);
        assert_eq!(index.len(), 1);
        let group = index.group_for_key(&cloud.key()).expect("iCloud group");
        let local_key = local_same.key();
        assert_eq!(group.local_keys, vec![local_key.clone()]);
        assert_eq!(group.cloud_keys, vec![cloud.key()]);
        assert_eq!(group.provider, CloudProvider::ICloud);
        let cached = store.load_local_hashes();
        assert_eq!(
            cached.get(&local_key).map(|hash| hash.checksum.as_str()),
            Some("AcW96XzA8CMFcrVWfJyAAy8aWWE6")
        );
        // A name that is not the same or an Original variation is skipped,
        // even when its bytes are the same.
        let other_key = photos[2].key();
        assert!(!cached.contains_key(&other_key));
        assert!(index.group_for_key(&other_key).is_none());
        // A matching name with a different size is skipped before hashing.
        let wrong_size_key = photos[3].key();
        assert!(!cached.contains_key(&wrong_size_key));
        assert!(index.group_for_key(&wrong_size_key).is_none());
        // A second run uses the cached local checksum and gives the same group.
        let second = find_duplicates(&photos, &[], &hashes, &store, &cancel);
        assert_eq!(second.len(), 1);
        assert_eq!(
            second.group_for_key(&cloud.key()).unwrap().local_keys,
            vec![local_key]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_name_and_size_with_different_hash_does_not_group() {
        let dir = std::env::temp_dir().join(format!(
            "bunnery_duplicates_wronghash_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let cloud_dir = dir.join("iCloud Photos").join("Photos");
        let local_dir = dir.join("Pictures");
        std::fs::create_dir_all(&cloud_dir).unwrap();
        std::fs::create_dir_all(&local_dir).unwrap();
        let cloud_file = cloud_dir.join("Photo_Original.JPG");
        let local_file = local_dir.join("photo.jpg");
        std::fs::write(&local_file, b"world").unwrap();
        let cloud = photo(&cloud_file, 0);
        let local = photo(&local_file, 5);
        let mut hashes = HashMap::new();
        hashes.insert(
            cloud.key(),
            IcloudHash {
                size: 5,
                checksum: "AcW96XzA8CMFcrVWfJyAAy8aWWE6".to_string(),
            },
        );
        let store = Store::new(dir.join("index.db"));
        let cancel = AtomicBool::new(false);
        let index = find_duplicates(
            &[cloud.clone(), local.clone()],
            &[],
            &hashes,
            &store,
            &cancel,
        );
        assert!(index.is_empty());
        assert!(index.group_for_key(&cloud.key()).is_none());
        let expected = icloud_checksum(&local_file, &cancel).unwrap();
        let cached = store.load_local_hashes();
        assert_eq!(
            cached
                .get(&local.key())
                .map(|entry| entry.checksum.as_str()),
            Some(expected.as_str())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cached_hash_is_reused_on_next_run() {
        let dir = std::env::temp_dir().join(format!(
            "bunnery_duplicates_cachehit_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let cloud_dir = dir.join("iCloud Photos").join("Photos");
        let local_dir = dir.join("Pictures");
        std::fs::create_dir_all(&cloud_dir).unwrap();
        std::fs::create_dir_all(&local_dir).unwrap();
        let cloud_file = cloud_dir.join("Photo_Original.JPG");
        let local_file = local_dir.join("photo.jpg");
        std::fs::write(&local_file, b"hello").unwrap();
        let cloud = photo(&cloud_file, 0);
        let local = photo(&local_file, 5);
        let mut hashes = HashMap::new();
        hashes.insert(
            cloud.key(),
            IcloudHash {
                size: 5,
                checksum: "AcW96XzA8CMFcrVWfJyAAy8aWWE6".to_string(),
            },
        );
        let store = Store::new(dir.join("index.db"));
        let cancel = AtomicBool::new(false);
        let photos = [cloud.clone(), local.clone()];
        let first = find_duplicates(&photos, &[], &hashes, &store, &cancel);
        assert_eq!(
            first.group_for_key(&cloud.key()).unwrap().local_keys,
            vec![local.key()]
        );
        // Change the bytes without changing the indexed size or modified time.
        // The second run must use the cached checksum and still group the file.
        std::fs::write(&local_file, b"world").unwrap();
        let second = find_duplicates(&photos, &[], &hashes, &store, &cancel);
        assert_eq!(
            second.group_for_key(&cloud.key()).unwrap().local_keys,
            vec![local.key()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cached_hash_is_invalidated_when_size_or_modified_time_changes() {
        let dir = std::env::temp_dir().join(format!(
            "bunnery_duplicates_cacheinvalidate_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let cloud_dir = dir.join("iCloud Photos").join("Photos");
        let local_dir = dir.join("Pictures");
        std::fs::create_dir_all(&cloud_dir).unwrap();
        std::fs::create_dir_all(&local_dir).unwrap();
        let cloud_file = cloud_dir.join("Photo_Original.JPG");
        let local_file = local_dir.join("photo.jpg");
        let cloud = photo(&cloud_file, 0);
        let cancel = AtomicBool::new(false);
        let store = Store::new(dir.join("index.db"));
        let mut hashes = HashMap::new();

        std::fs::write(&local_file, b"hello").unwrap();
        let local = photo(&local_file, 5);
        hashes.insert(
            cloud.key(),
            IcloudHash {
                size: 5,
                checksum: "AcW96XzA8CMFcrVWfJyAAy8aWWE6".to_string(),
            },
        );
        let first = find_duplicates(
            &[cloud.clone(), local.clone()],
            &[],
            &hashes,
            &store,
            &cancel,
        );
        assert_eq!(
            first.group_for_key(&cloud.key()).unwrap().local_keys,
            vec![local.key()]
        );

        // Change the size and the expected checksum.
        std::fs::write(&local_file, b"hello world").unwrap();
        let new_checksum = icloud_checksum(&local_file, &cancel).unwrap();
        let local = photo(&local_file, 11);
        hashes.insert(
            cloud.key(),
            IcloudHash {
                size: 11,
                checksum: new_checksum.clone(),
            },
        );
        let second = find_duplicates(
            &[cloud.clone(), local.clone()],
            &[],
            &hashes,
            &store,
            &cancel,
        );
        assert_eq!(
            second.group_for_key(&cloud.key()).unwrap().local_keys,
            vec![local.key()]
        );
        let cached = store.load_local_hashes();
        let entry = cached.get(&local.key()).unwrap();
        assert_eq!(entry.size, 11);
        assert_eq!(entry.checksum, new_checksum);

        // Keep the size, change the bytes and the modified time.
        std::fs::write(&local_file, b"world").unwrap();
        let new_checksum = icloud_checksum(&local_file, &cancel).unwrap();
        let local = photo_with_modified(&local_file, 5, 2);
        hashes.insert(
            cloud.key(),
            IcloudHash {
                size: 5,
                checksum: new_checksum.clone(),
            },
        );
        let third = find_duplicates(
            &[cloud.clone(), local.clone()],
            &[],
            &hashes,
            &store,
            &cancel,
        );
        assert_eq!(
            third.group_for_key(&cloud.key()).unwrap().local_keys,
            vec![local.key()]
        );
        let cached = store.load_local_hashes();
        let entry = cached.get(&local.key()).unwrap();
        assert_eq!(entry.size, 5);
        assert_eq!(entry.date_modified, 2);
        assert_eq!(entry.checksum, new_checksum);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_and_missing_files_are_not_grouped() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_duplicates_missing_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("OneDrive")).unwrap();
        std::fs::create_dir_all(dir.join("Local")).unwrap();
        let cloud = dir.join("OneDrive").join("a.jpg");
        let local = dir.join("Local").join("a.jpg");
        std::fs::write(&cloud, b"").unwrap();
        std::fs::write(&local, b"").unwrap();
        let missing = dir.join("Local").join("missing.jpg");
        let photos = vec![
            photo(&cloud, 0),
            photo(&local, 0),
            photo(&PathBuf::from("C:\\Pictures\\missing.jpg"), 10),
        ];
        let store = Store::new(dir.join("index.db"));
        let index = find_duplicates(
            &photos,
            &[],
            &HashMap::new(),
            &store,
            &AtomicBool::new(false),
        );
        assert!(index.is_empty());
        assert!(!files_equal(&missing, &local));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

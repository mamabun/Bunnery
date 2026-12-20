//! Cloud storage helpers: which cloud service a photo belongs to, whether it
//! is stored online only, and how to download (hydrate) it on demand.

use std::io;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudProvider {
    OneDrive,
    ICloud,
    Dropbox,
    GoogleDrive,
    Other,
}

impl CloudProvider {
    pub fn label(self) -> &'static str {
        match self {
            CloudProvider::OneDrive => "OneDrive",
            CloudProvider::ICloud => "iCloud",
            CloudProvider::Dropbox => "Dropbox",
            CloudProvider::GoogleDrive => "Google Drive",
            CloudProvider::Other => "Cloud",
        }
    }
}

/// Case-insensitive search for an ASCII needle, without allocating.
fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let hay = haystack.as_bytes();
    let needle = needle.as_bytes();
    if hay.len() < needle.len() {
        return false;
    }
    hay.windows(needle.len()).any(|window| {
        window
            .iter()
            .zip(needle)
            .all(|(&a, &b)| a.eq_ignore_ascii_case(&b))
    })
}

/// Which cloud service holds this photo, based on its folder path.
/// Returns `None` for local folders.
pub fn provider_for(path: &Path) -> Option<CloudProvider> {
    let text = path.to_string_lossy();
    if contains_ascii_case_insensitive(&text, "onedrive") {
        Some(CloudProvider::OneDrive)
    } else if contains_ascii_case_insensitive(&text, "icloud") {
        Some(CloudProvider::ICloud)
    } else if contains_ascii_case_insensitive(&text, "dropbox") {
        Some(CloudProvider::Dropbox)
    } else if contains_ascii_case_insensitive(&text, "google drive")
        || contains_ascii_case_insensitive(&text, "googledrive")
    {
        Some(CloudProvider::GoogleDrive)
    } else {
        None
    }
}

/// True when the file is a cloud placeholder that must be downloaded before
/// its content can be read. Checking this does not download the file.
pub fn is_online_only(path: &Path) -> bool {
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x4_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    file_attributes(path)
        .map(|a| {
            a & (FILE_ATTRIBUTE_OFFLINE
                | FILE_ATTRIBUTE_RECALL_ON_OPEN
                | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
                != 0
        })
        .unwrap_or(false)
}

#[cfg(windows)]
fn file_attributes(path: &Path) -> Option<u32> {
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| meta.file_attributes())
}

#[cfg(not(windows))]
fn file_attributes(_path: &Path) -> Option<u32> {
    None
}

/// Download a cloud-only file by reading it to the end. The sync provider
/// (OneDrive, iCloud, ...) fetches the file on demand when it is opened.
pub fn hydrate(path: &Path) -> Result<(), String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    io::copy(&mut file, &mut io::sink()).map_err(|e| e.to_string())?;
    Ok(())
}

/// Short message for the viewer when an on-demand download fails.
pub fn download_error_message(path: &Path) -> String {
    match provider_for(path) {
        Some(provider) => format!("Could not download this photo from {}.", provider.label()),
        None => "This cloud photo could not be downloaded.".to_string(),
    }
}

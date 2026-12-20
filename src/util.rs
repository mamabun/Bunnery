use std::path::{Path, PathBuf};

/// Image file extensions the gallery shows. Common formats use the `image`
/// crate; HEIC, HEIF, AVIF and RAW formats use the Windows image codecs.
pub const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jfif", "png", "gif", "bmp", "webp", "tif", "tiff", "ico", "heic", "heif",
    "avif", "psd", "xcf", "cr2", "cr3", "crw", "dng", "nef", "nrw", "arw", "srf", "sr2", "raf",
    "rw2", "orf", "pef", "srw", "raw", "rwl", "3fr", "erf", "mef", "mos", "mrw", "x3f",
];

/// Photo or video passed on the command line, for example by a file association.
pub fn launch_file() -> Option<PathBuf> {
    for arg in std::env::args_os().skip(1) {
        let text = arg.to_string_lossy();
        if text.starts_with('-') {
            continue;
        }
        let path = PathBuf::from(&arg);
        if path.is_file() && (is_image_path(&path) || is_video_path(&path)) {
            return Some(path);
        }
    }
    None
}

/// Camera RAW extensions. These open with the develop panel in the viewer.
pub const RAW_EXTENSIONS: &[&str] = &[
    "cr2", "cr3", "crw", "dng", "nef", "nrw", "arw", "srf", "sr2", "raf", "rw2", "orf", "pef",
    "srw", "raw", "rwl", "3fr", "erf", "mef", "mos", "mrw", "x3f",
];

/// Video file extensions listed in the Videos tab.
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "wmv", "avi", "mkv", "webm", "3gp", "3g2", "mpg", "mpeg", "asf", "mts",
    "m2ts",
];

/// Bump this when the thumbnail format or size changes, to invalidate the cache.
pub const THUMB_CACHE_VERSION: u32 = 3;

/// Folder for Bunnery's own data: the index database, thumbnail cache and log.
pub fn app_data_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        PathBuf::from(local).join("Bunnery")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("Bunnery")
    } else {
        PathBuf::from("Bunnery")
    }
}

pub fn ensure_dir(path: &Path) {
    let _ = std::fs::create_dir_all(path);
}

/// The folders that hold the user's photos: Pictures, and OneDrive\Pictures when present.
pub fn picture_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut add = |p: PathBuf| {
        if p.is_dir() {
            let key = path_key(&p);
            if !roots.iter().any(|r| path_key(r) == key) {
                roots.push(p);
            }
        }
    };
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let profile = PathBuf::from(profile);
        add(profile.join("Pictures"));
        let onedrive = std::env::var_os("OneDrive")
            .map(PathBuf::from)
            .unwrap_or_else(|| profile.join("OneDrive"));
        add(onedrive.join("Pictures"));
    }
    roots
}

/// Normalized key for a path. Windows paths are case-insensitive.
pub fn path_key(path: &Path) -> String {
    let text = path.to_string_lossy();
    if text.contains('/') {
        text.replace('/', "\\").to_lowercase()
    } else {
        text.to_lowercase()
    }
}

fn has_extension(ext: &str, list: &[&str]) -> bool {
    list.iter().any(|item| ext.eq_ignore_ascii_case(item))
}

pub fn is_image_path(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        return has_extension(ext, IMAGE_EXTENSIONS);
    }
    // A file named only ".jpg" has no extension in Rust's path rules.
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix('.'))
        .map(|rest| has_extension(rest, IMAGE_EXTENSIONS))
        .unwrap_or(false)
}

/// Images that can use the basic drawing editor. RAW files use the develop
/// panel instead.
pub fn is_editable_image_path(path: &Path) -> bool {
    is_image_path(path) && !is_raw_path(path)
}

pub fn is_raw_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| has_extension(ext, RAW_EXTENSIONS))
        .unwrap_or(false)
}

pub fn is_psd_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("psd"))
        .unwrap_or(false)
}

pub fn is_xcf_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("xcf"))
        .unwrap_or(false)
}

pub fn is_video_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| has_extension(e, VIDEO_EXTENSIONS))
        .unwrap_or(false)
}

/// Open a file or folder with the default Windows app.
pub fn open_with_default_app(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::PCWSTR;
        let operation = wide("open");
        let file = wide(&path.to_string_lossy());
        let result = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(operation.as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if result.0 as isize > 32 {
            Ok(())
        } else {
            Err(format!(
                "could not open the file (code {})",
                result.0 as isize
            ))
        }
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// UTF-16, NUL-terminated string for Win32 calls.
#[cfg(windows)]
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn local_dt(ms: i64) -> chrono::DateTime<chrono::Local> {
    use chrono::{Local, TimeZone};
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| dt.with_timezone(&Local))
        .unwrap_or_else(|| Local.timestamp_millis_opt(0).unwrap())
}

/// Day identity of a timestamp in local time, used to group photos.
pub fn day_bucket(ms: i64) -> (i32, u32) {
    use chrono::Datelike;
    let date = local_dt(ms).date_naive();
    (date.year(), date.ordinal())
}

/// Header label for a day: "Today", "Yesterday" or "December 17, 2026".
pub fn day_label(ms: i64, now_ms: i64) -> String {
    use chrono::Datelike;
    let date = local_dt(ms).date_naive();
    let today = local_dt(now_ms).date_naive();
    if date == today {
        "Today".to_string()
    } else if Some(date) == today.pred_opt() {
        "Yesterday".to_string()
    } else {
        format!("{} {}, {}", date.format("%B"), date.day(), date.year())
    }
}

/// Short day label for tight gallery headers: "Today", "Yesterday" or
/// "Dec 17, 2026".
pub fn short_day_label(ms: i64, now_ms: i64) -> String {
    let full = day_label(ms, now_ms);
    if full == "Today" || full == "Yesterday" {
        return full;
    }
    use chrono::Datelike;
    let date = local_dt(ms).date_naive();
    format!("{} {}, {}", date.format("%b"), date.day(), date.year())
}

/// Full calendar day, for example "December 17, 2026".
pub fn date_label(ms: i64) -> String {
    use chrono::Datelike;
    let date = local_dt(ms).date_naive();
    format!("{} {}, {}", date.format("%B"), date.day(), date.year())
}

/// Local calendar year of a timestamp, used by the timeline rail.
pub fn local_year(ms: i64) -> i32 {
    use chrono::Datelike;
    // A UTC date away from New Year cannot change year in any time zone
    // (UTC-12 to UTC+14), so avoid the slower local time lookup.
    if let Some(utc) = chrono::DateTime::from_timestamp_millis(ms) {
        let month = utc.month();
        let day = utc.day();
        if !((month == 1 && day == 1) || (month == 12 && day == 31)) {
            return utc.year();
        }
    }
    local_dt(ms).year()
}

/// Unix time in milliseconds of local midnight for the local day that holds
/// `ms`. Returns None when local midnight is skipped or repeated by a time
/// zone clock change.
pub fn local_day_start_ms(ms: i64) -> Option<i64> {
    use chrono::{Local, LocalResult, TimeZone};
    let date = local_dt(ms).date_naive();
    let midnight = date.and_hms_opt(0, 0, 0)?;
    match Local.from_local_datetime(&midnight) {
        LocalResult::Single(dt) => Some(dt.timestamp_millis()),
        LocalResult::Ambiguous(earliest, _) => Some(earliest.timestamp_millis()),
        LocalResult::None => None,
    }
}

/// Month and year, as shown in the timeline pill: "June 2022".
pub fn month_year_label(ms: i64) -> String {
    use chrono::Datelike;
    let dt = local_dt(ms);
    format!("{} {}", dt.format("%B"), dt.year())
}

/// Full date and time for the viewer: "December 17, 2026 at 2:34 PM".
pub fn full_datetime_label(ms: i64) -> String {
    use chrono::{Datelike, Timelike};
    let dt = local_dt(ms);
    let hour = dt.hour() % 12;
    let hour = if hour == 0 { 12 } else { hour };
    let suffix = if dt.hour() < 12 { "AM" } else { "PM" };
    format!(
        "{} {}, {} at {}:{:02} {}",
        dt.format("%B"),
        dt.day(),
        dt.year(),
        hour,
        dt.minute(),
        suffix
    )
}

/// "12345" -> "12,345"
pub fn format_count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let value = bytes as f64;
    if value >= KB * KB * KB {
        format!("{:.1} GB", value / (KB * KB * KB))
    } else if value >= KB * KB {
        format!("{:.1} MB", value / (KB * KB))
    } else if value >= KB {
        format!("{:.0} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Folder with sample photos for the ignored live tests.
/// Set the `BUNNERY_TEST_PICTURES` environment variable to enable them.
#[cfg(test)]
pub fn test_pictures_dir() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("BUNNERY_TEST_PICTURES")?);
    path.is_dir().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, TimeZone};

    #[test]
    fn fast_local_year_matches_local_time() {
        for year in [1970, 2000, 2024, 2026] {
            let base = chrono::NaiveDate::from_ymd_opt(year, 12, 31)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap();
            for hours in [-36i64, -24, -13, -12, -1, 0, 1, 12, 13, 24, 36] {
                let ms =
                    chrono::Utc.from_utc_datetime(&base).timestamp_millis() + hours * 3_600_000;
                assert_eq!(local_year(ms), local_dt(ms).year(), "ms={ms}");
            }
        }
    }

    #[test]
    fn local_day_start_is_at_local_midnight() {
        let base = chrono::Utc
            .with_ymd_and_hms(2026, 6, 15, 12, 0, 0)
            .unwrap()
            .timestamp_millis();
        for hours in [-11i64, -1, 0, 1, 11] {
            let ms = base + hours * 3_600_000;
            if let Some(start) = local_day_start_ms(ms) {
                let day = local_dt(ms).date_naive();
                assert!(start <= ms, "ms={ms}, start={start}");
                assert_eq!(local_dt(start).date_naive(), day);
                assert_ne!(local_dt(start - 1).date_naive(), day);
            }
        }
    }
}

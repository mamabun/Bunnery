//! Take a screenshot with the Windows Snipping Tool and bring the result back
//! into Bunnery. The native tool supplies the capture modes and delay timer.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::util;

/// Start the native Windows snipping overlay (`ms-screenclip:`).
#[cfg(windows)]
pub fn launch_native_screenshot() -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::PCWSTR;

    let operation = util::wide("open");
    let uri = util::wide("ms-screenclip:");
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(operation.as_ptr()),
            PCWSTR(uri.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!(
            "could not open the Windows screenshot tool (code {})",
            result.0 as isize
        ))
    }
}

#[cfg(not(windows))]
pub fn launch_native_screenshot() -> Result<(), String> {
    Err("Screenshots are only available on Windows.".to_string())
}

/// True while the Snipping Tool overlay window is visible.
#[cfg(windows)]
pub fn snipping_overlay_visible() -> bool {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows::core::BOOL;

    static FOUND: AtomicBool = AtomicBool::new(false);
    FOUND.store(false, Ordering::Relaxed);

    unsafe extern "system" fn callback(hwnd: HWND, _lparam: LPARAM) -> BOOL {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return BOOL(1);
            }
            let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return BOOL(1);
            };
            let mut buffer = [0u16; 512];
            let mut size = buffer.len() as u32;
            let result = QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(buffer.as_mut_ptr()),
                &mut size,
            );
            let _ = CloseHandle(process);
            if result.is_ok() {
                let name = String::from_utf16_lossy(&buffer[..size as usize]);
                let is_snipping_tool = Path::new(&name)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.eq_ignore_ascii_case("SnippingTool.exe"));
                if is_snipping_tool {
                    FOUND.store(true, Ordering::Relaxed);
                    return BOOL(0);
                }
            }
            BOOL(1)
        }
    }

    unsafe {
        let _ = EnumWindows(Some(callback), LPARAM(0));
    }
    FOUND.load(Ordering::Relaxed)
}

#[cfg(not(windows))]
pub fn snipping_overlay_visible() -> bool {
    false
}

/// The standard Pictures\Screenshots folder, where Snipping Tool saves files.
pub fn screenshots_dir() -> Option<PathBuf> {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        return Some(PathBuf::from(profile).join("Pictures").join("Screenshots"));
    }
    util::picture_roots()
        .into_iter()
        .next()
        .map(|pictures| pictures.join("Screenshots"))
}

/// Folders Snipping Tool may save to: Pictures\Screenshots and OneDrive\Pictures\Screenshots.
pub fn screenshot_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut add = |path: PathBuf| {
        let key = util::path_key(&path);
        if !dirs.iter().any(|existing| util::path_key(existing) == key) {
            dirs.push(path);
        }
    };
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        add(PathBuf::from(profile).join("Pictures").join("Screenshots"));
        let onedrive = std::env::var_os("OneDrive")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join("OneDrive")
            });
        add(onedrive.join("Pictures").join("Screenshots"));
    }
    for root in util::picture_roots() {
        add(root.join("Screenshots"));
    }
    dirs
}

/// Snapshot the image files already in the screenshot folders.
pub fn snapshot_files() -> HashSet<String> {
    let mut known = HashSet::new();
    for dir in screenshot_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && util::is_image_path(&path) {
                known.insert(util::path_key(&path));
            }
        }
    }
    known
}

/// Find a new image in the screenshot folders that is not in the snapshot.
pub fn find_new_screenshot(known: &HashSet<String>) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for dir in screenshot_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() || !util::is_image_path(&path) {
                continue;
            }
            if known.contains(&util::path_key(&path)) {
                continue;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(old, _)| modified >= *old) {
                best = Some((modified, path));
            }
        }
    }
    best.map(|(_, path)| path)
}

fn unique_screenshot_path(dir: &Path) -> PathBuf {
    let stamp = chrono::Local::now().format("%Y-%m-%d %H%M%S");
    let mut candidate = dir.join(format!("Screenshot {stamp}.png"));
    let mut number = 2u32;
    while candidate.exists() && number < 10_000 {
        candidate = dir.join(format!("Screenshot {stamp} ({number}).png"));
        number += 1;
    }
    candidate
}

/// Save an image from the clipboard when Snipping Tool did not save a file.
/// Returns `Ok(None)` when the clipboard does not hold an image.
#[cfg(windows)]
pub fn save_clipboard_image_to_pictures() -> Result<Option<PathBuf>, String> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    const CF_DIB: u32 = 8;
    const CF_DIBV5: u32 = 17;

    unsafe {
        if IsClipboardFormatAvailable(CF_DIBV5).is_err()
            && IsClipboardFormatAvailable(CF_DIB).is_err()
        {
            return Ok(None);
        }
        OpenClipboard(None).map_err(|e| format!("could not open the clipboard: {e}"))?;
        let result = (|| -> Result<Option<PathBuf>, String> {
            for format in [CF_DIBV5, CF_DIB] {
                if IsClipboardFormatAvailable(format).is_err() {
                    continue;
                }
                let Ok(handle) = GetClipboardData(format) else {
                    continue;
                };
                let hglobal = HGLOBAL(handle.0);
                let pointer = GlobalLock(hglobal);
                if pointer.is_null() {
                    continue;
                }
                let size = GlobalSize(hglobal);
                let bytes = std::slice::from_raw_parts(pointer as *const u8, size).to_vec();
                let _ = GlobalUnlock(hglobal);
                let Some(image) = dib_to_rgba_image(&bytes) else {
                    continue;
                };
                let dir = screenshots_dir()
                    .ok_or_else(|| "could not find your Pictures folder".to_string())?;
                std::fs::create_dir_all(&dir)
                    .map_err(|e| format!("could not create the Screenshots folder: {e}"))?;
                let path = unique_screenshot_path(&dir);
                image
                    .save(&path)
                    .map_err(|e| format!("could not save the screenshot: {e}"))?;
                return Ok(Some(path));
            }
            Ok(None)
        })();
        let _ = CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
pub fn save_clipboard_image_to_pictures() -> Result<Option<PathBuf>, String> {
    Ok(None)
}

#[cfg(windows)]
pub fn clipboard_sequence() -> u32 {
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

#[cfg(not(windows))]
pub fn clipboard_sequence() -> u32 {
    0
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    read_u32(bytes, offset).map(|value| value as i32)
}

fn mask_channel(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max = mask >> shift;
    let raw = (value & mask) >> shift;
    if max == 0 {
        0
    } else {
        ((raw as u64 * 255 + max as u64 / 2) / max as u64) as u8
    }
}

/// Convert a Windows DIB (CF_DIB / CF_DIBV5) into an RGBA image.
pub fn dib_to_rgba_image(bytes: &[u8]) -> Option<image::RgbaImage> {
    let header_size = read_u32(bytes, 0)? as usize;
    if header_size < 40 || header_size > bytes.len() {
        return None;
    }
    let width = read_i32(bytes, 4)?;
    let height = read_i32(bytes, 8)?;
    if width <= 0 || height == 0 {
        return None;
    }
    let width = width as usize;
    let top_down = height < 0;
    let height = height.unsigned_abs() as usize;
    if read_u16(bytes, 12)? != 1 {
        return None;
    }
    let bit_count = read_u16(bytes, 14)?;
    let compression = read_u32(bytes, 16)?;
    let mut pixel_offset = header_size;
    let mut masks = (0, 0, 0);
    match (bit_count, compression) {
        (32, 3) | (32, 6) => {
            masks = (
                read_u32(bytes, 40)?,
                read_u32(bytes, 44)?,
                read_u32(bytes, 48)?,
            );
            if header_size == 40 {
                pixel_offset = if compression == 6 { 56 } else { 52 };
            }
        }
        (32, 0) | (24, 0) => {}
        _ => return None,
    }
    let bytes_per_pixel = (bit_count / 8) as usize;
    let row_stride = if bit_count == 32 {
        width.checked_mul(bytes_per_pixel)?
    } else {
        width.checked_mul(bytes_per_pixel)?.div_ceil(4) * 4
    };
    let required = pixel_offset.checked_add(row_stride.checked_mul(height)?)?;
    if bytes.len() < required {
        return None;
    }
    let mut rgba = Vec::with_capacity(width.checked_mul(height)?.checked_mul(4)?);
    for y in 0..height {
        let source_y = if top_down { y } else { height - 1 - y };
        let row_start = pixel_offset + source_y * row_stride;
        for x in 0..width {
            if bit_count == 32 {
                let value = read_u32(bytes, row_start + x * 4)?;
                let (r, g, b) = if compression == 0 {
                    (
                        ((value >> 16) & 0xff) as u8,
                        ((value >> 8) & 0xff) as u8,
                        (value & 0xff) as u8,
                    )
                } else {
                    let (r_mask, g_mask, b_mask) = if masks.0 == 0 && masks.1 == 0 && masks.2 == 0 {
                        (0x00ff_0000, 0x0000_ff00, 0x0000_00ff)
                    } else {
                        masks
                    };
                    (
                        mask_channel(value, r_mask),
                        mask_channel(value, g_mask),
                        mask_channel(value, b_mask),
                    )
                };
                rgba.extend_from_slice(&[r, g, b, 255]);
            } else {
                let offset = row_start + x * 3;
                let b = *bytes.get(offset)?;
                let g = *bytes.get(offset + 1)?;
                let r = *bytes.get(offset + 2)?;
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
    }
    image::RgbaImage::from_raw(width as u32, height as u32, rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_bottom_up_32_bit_dib() {
        let mut bytes = vec![0u8; 40 + 2 * 2 * 4];
        bytes[0..4].copy_from_slice(&40u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&2i32.to_le_bytes());
        bytes[8..12].copy_from_slice(&2i32.to_le_bytes());
        bytes[12..14].copy_from_slice(&1u16.to_le_bytes());
        bytes[14..16].copy_from_slice(&32u16.to_le_bytes());
        // Bottom row: pixels (R=3,G=2,B=1) and (R=6,G=5,B=4).
        bytes[40..44].copy_from_slice(&0x0003_0201u32.to_le_bytes());
        bytes[44..48].copy_from_slice(&0x0006_0504u32.to_le_bytes());
        // Top row: pixels (R=9,G=8,B=7) and (R=12,G=11,B=10).
        bytes[48..52].copy_from_slice(&0x0009_0807u32.to_le_bytes());
        bytes[52..56].copy_from_slice(&0x000c_0b0au32.to_le_bytes());
        let image = dib_to_rgba_image(&bytes).expect("image");
        assert_eq!(image.dimensions(), (2, 2));
        assert_eq!(image.get_pixel(0, 0).0, [9, 8, 7, 255]);
        assert_eq!(image.get_pixel(1, 0).0, [12, 11, 10, 255]);
        assert_eq!(image.get_pixel(0, 1).0, [3, 2, 1, 255]);
        assert_eq!(image.get_pixel(1, 1).0, [6, 5, 4, 255]);
    }

    #[test]
    fn rejects_truncated_dib() {
        let bytes = vec![0u8; 40];
        assert!(dib_to_rgba_image(&bytes).is_none());
    }
}

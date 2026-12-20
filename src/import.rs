//! Import photos and videos from a folder, network share or connected device
//! into the local Pictures folder (`Pictures\Imported`).

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use walkdir::WalkDir;

use crate::util;

pub enum ImportEvent {
    Progress { done: usize, total: usize },
    Finished(ImportSummary),
}

pub struct ImportSummary {
    pub copied: usize,
    pub failed: usize,
    pub errors: Vec<String>,
    /// Paths of the files that were copied into the destination folder.
    pub copied_paths: Vec<PathBuf>,
}

/// The local Pictures folder.
pub fn pictures_dir() -> Option<PathBuf> {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        return Some(PathBuf::from(profile).join("Pictures"));
    }
    util::picture_roots().into_iter().next()
}

/// Folder where imported items are copied: `Pictures\Imported`.
pub fn destination_dir() -> Option<PathBuf> {
    pictures_dir().map(|pictures| pictures.join("Imported"))
}

/// Check that a source file or folder can be imported into the destination
/// folder.
pub fn check_source(source: &Path, destination: &Path) -> Result<(), String> {
    if !source.exists() {
        return Err(format!("{} does not exist.", source.display()));
    }
    let src = util::path_key(source);
    let dst = util::path_key(destination);
    let src = src.trim_end_matches('\\');
    let dst = dst.trim_end_matches('\\');
    let dst_prefix = format!("{dst}\\");
    if source.is_file() {
        if src == dst || src.starts_with(&dst_prefix) {
            return Err("Choose a file outside your Pictures\\Imported folder.".to_string());
        }
        return Ok(());
    }
    if !source.is_dir() {
        return Err(format!("{} is not a file or folder.", source.display()));
    }
    if crate::cloud::provider_for(source).is_some() {
        return Err("Choose a folder outside cloud storage.".to_string());
    }
    let src_prefix = format!("{src}\\");
    if dst == src || dst.starts_with(&src_prefix) {
        return Err(
            "Choose a folder other than your Pictures folder (or a folder that contains it)."
                .to_string(),
        );
    }
    if src == dst || src.starts_with(&dst_prefix) {
        return Err("Choose a folder outside your Pictures\\Imported folder.".to_string());
    }
    Ok(())
}

fn collect_files(
    sources: &[PathBuf],
    destination: &Path,
    errors: &mut Vec<String>,
) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for source in sources {
        if let Err(e) = check_source(source, destination) {
            crate::logging::warn(format!("import: {} skipped: {e}", source.display()));
            errors.push(e);
            continue;
        }
        if source.is_file() {
            if util::is_image_path(source) || util::is_video_path(source) {
                files.push(source.to_path_buf());
            }
            continue;
        }
        let walker = WalkDir::new(source)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                if entry.depth() == 0 {
                    return true;
                }
                let name = entry.file_name().to_string_lossy();
                if matches!(
                    name.as_ref(),
                    "System Volume Information"
                        | "$RECYCLE.BIN"
                        | "$Recycle.Bin"
                        | ".thumbnails"
                        | ".Thumbnails"
                ) {
                    return false;
                }
                !name.starts_with('.') && !name.starts_with('$')
            });
        for entry in walker {
            let Ok(entry) = entry else {
                continue;
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if crate::cloud::provider_for(path).is_some() {
                continue;
            }
            if util::is_image_path(path) || util::is_video_path(path) {
                files.push(path.to_path_buf());
            }
        }
    }
    files
}

pub(crate) fn unique_destination(destination: &Path, file_name: &std::ffi::OsStr) -> PathBuf {
    let candidate = destination.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let extension = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let mut number = 1u32;
    loop {
        let candidate = destination.join(format!("{stem} ({number}){extension}"));
        if !candidate.exists() {
            return candidate;
        }
        number += 1;
    }
}

pub(crate) fn copy_file(source: &Path, destination: &Path) -> Result<PathBuf, String> {
    let Some(name) = source.file_name() else {
        return Err("missing file name".to_string());
    };
    let target = unique_destination(destination, name);
    let modified = std::fs::metadata(source)
        .ok()
        .and_then(|meta| meta.modified().ok());
    std::fs::copy(source, &target).map_err(|e| e.to_string())?;
    // Keep the original photo date, so the item lands at the right place in the timeline.
    if let Some(modified) = modified
        && let Ok(file) = std::fs::OpenOptions::new().write(true).open(&target)
    {
        let _ = file.set_modified(modified);
    }
    Ok(target)
}

/// Copy the supported photos and videos from the sources into the destination
/// folder. Sends progress and a final summary on `tx`.
pub fn run_import(sources: Vec<PathBuf>, destination: PathBuf, tx: &Sender<ImportEvent>) {
    let started = Instant::now();
    if let Err(e) = std::fs::create_dir_all(&destination) {
        let _ = tx.send(ImportEvent::Finished(ImportSummary {
            copied: 0,
            failed: 0,
            errors: vec![format!("Could not create the Imported folder: {e}")],
            copied_paths: Vec::new(),
        }));
        return;
    }
    let mut errors = Vec::new();
    let files = collect_files(&sources, &destination, &mut errors);
    let total = files.len();
    if total == 0 {
        let _ = tx.send(ImportEvent::Finished(ImportSummary {
            copied: 0,
            failed: 0,
            errors,
            copied_paths: Vec::new(),
        }));
        return;
    }
    let _ = tx.send(ImportEvent::Progress { done: 0, total });
    let mut copied = 0usize;
    let mut failed = 0usize;
    let mut last_report = Instant::now();
    let mut copy_errors: Vec<String> = Vec::new();
    let mut copied_paths: Vec<PathBuf> = Vec::with_capacity(total);
    for (index, file) in files.iter().enumerate() {
        match copy_file(file, &destination) {
            Ok(path) => {
                copied += 1;
                copied_paths.push(path);
            }
            Err(e) => {
                failed += 1;
                if copy_errors.len() < 5 {
                    copy_errors.push(format!(
                        "{}: {e}",
                        file.file_name().unwrap_or_default().to_string_lossy()
                    ));
                }
            }
        }
        if last_report.elapsed() >= Duration::from_millis(120) || index + 1 == total {
            last_report = Instant::now();
            let _ = tx.send(ImportEvent::Progress {
                done: copied + failed,
                total,
            });
        }
    }
    errors.extend(copy_errors);
    crate::logging::info(format!(
        "import: copied {copied}, failed {failed} from {} source(s) into {} in {} ms",
        sources.len(),
        destination.display(),
        started.elapsed().as_millis()
    ));
    let _ = tx.send(ImportEvent::Finished(ImportSummary {
        copied,
        failed,
        errors,
        copied_paths,
    }));
}

/// Start the import on a background thread.
pub fn start_import(sources: Vec<PathBuf>, tx: Sender<ImportEvent>) {
    std::thread::spawn(move || {
        let Some(destination) = destination_dir() else {
            let _ = tx.send(ImportEvent::Finished(ImportSummary {
                copied: 0,
                failed: 0,
                errors: vec!["Could not find your Pictures folder.".to_string()],
                copied_paths: Vec::new(),
            }));
            return;
        };
        run_import(sources, destination, &tx);
    });
}

/// Show the Windows folder picker. Returns the chosen folders (empty when the
/// user cancels).
pub fn pick_folders() -> Result<Vec<PathBuf>, String> {
    pick_folders_titled("Import photos and videos", "Import this folder")
}

/// Show the folder picker for adding library folders.
pub fn pick_library_folders() -> Result<Vec<PathBuf>, String> {
    pick_folders_titled("Add library folders", "Add to Bunnery")
}

/// Show the folder picker for exporting selected files.
pub fn pick_export_folder() -> Result<Option<PathBuf>, String> {
    let folders = pick_folders_titled("Export photos and videos", "Export here")?;
    Ok(folders.into_iter().next())
}

#[cfg(windows)]
fn pick_folders_titled(title_text: &str, ok_text: &str) -> Result<Vec<PathBuf>, String> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree,
    };
    use windows::Win32::UI::Shell::{
        FOS_ALLOWMULTISELECT, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
        FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
    };
    use windows::core::{PCWSTR, PWSTR};

    unsafe {
        // The dialog needs COM on the UI thread. Ignore errors when COM is already set up.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("Could not open the folder picker: {e}"))?;
        let options = dialog
            .GetOptions()
            .map_err(|e| format!("Could not set up the folder picker: {e}"))?;
        dialog
            .SetOptions(
                options
                    | FOS_PICKFOLDERS
                    | FOS_FORCEFILESYSTEM
                    | FOS_PATHMUSTEXIST
                    | FOS_ALLOWMULTISELECT,
            )
            .map_err(|e| format!("Could not set up the folder picker: {e}"))?;
        let title = util::wide(title_text);
        let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
        let ok_label = util::wide(ok_text);
        let _ = dialog.SetOkButtonLabel(PCWSTR(ok_label.as_ptr()));

        if let Err(e) = dialog.Show(None) {
            // ERROR_CANCELLED (0x800704C7): the user closed the dialog.
            if e.code().0 as u32 == 0x800704C7 {
                return Ok(Vec::new());
            }
            return Err(format!("Could not show the folder picker: {e}"));
        }

        let results = dialog
            .GetResults()
            .map_err(|e| format!("Could not read the chosen folder: {e}"))?;
        let count = results
            .GetCount()
            .map_err(|e| format!("Could not read the chosen folder: {e}"))?;
        let mut folders = Vec::new();
        for index in 0..count {
            let item = results
                .GetItemAt(index)
                .map_err(|e| format!("Could not read the chosen folder: {e}"))?;
            let name: PWSTR = item
                .GetDisplayName(SIGDN_FILESYSPATH)
                .map_err(|e| format!("Could not read the chosen folder: {e}"))?;
            let text = name.to_string().unwrap_or_default();
            CoTaskMemFree(Some(name.0 as *const _));
            if !text.is_empty() {
                folders.push(PathBuf::from(text));
            }
        }
        Ok(folders)
    }
}

#[cfg(not(windows))]
fn pick_folders_titled(_title_text: &str, _ok_text: &str) -> Result<Vec<PathBuf>, String> {
    Err("The folder picker is only available on Windows.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("bunnery_import_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn summary_from(events: Vec<ImportEvent>) -> Option<ImportSummary> {
        events.into_iter().find_map(|event| match event {
            ImportEvent::Finished(summary) => Some(summary),
            ImportEvent::Progress { .. } => None,
        })
    }

    #[test]
    fn imports_images_and_videos_without_overwriting() {
        let root = temp_dir("basic");
        let source = root.join("device").join("DCIM");
        let destination = root.join("Pictures").join("Imported");
        std::fs::create_dir_all(source.join("sub")).unwrap();
        std::fs::write(source.join("a.jpg"), b"jpeg-one").unwrap();
        std::fs::write(source.join("clip.mp4"), b"video").unwrap();
        std::fs::write(source.join("note.txt"), b"ignore").unwrap();
        std::fs::write(source.join("sub").join("a.jpg"), b"jpeg-two").unwrap();

        let (tx, rx) = channel();
        run_import(vec![source.clone()], destination.clone(), &tx);
        drop(tx);
        let summary = summary_from(rx.iter().collect()).expect("finished");
        assert_eq!(summary.copied, 3);
        assert_eq!(summary.failed, 0);
        assert_eq!(summary.copied_paths.len(), 3);
        assert!(summary.copied_paths.contains(&destination.join("a.jpg")));
        assert!(
            summary
                .copied_paths
                .contains(&destination.join("a (1).jpg"))
        );
        assert!(summary.copied_paths.contains(&destination.join("clip.mp4")));
        assert!(destination.join("a.jpg").is_file());
        assert!(destination.join("a (1).jpg").is_file());
        assert!(destination.join("clip.mp4").is_file());
        assert!(!destination.join("note.txt").exists());

        // Importing the same folder again adds numbered copies.
        let (tx, rx) = channel();
        run_import(vec![source.clone()], destination.clone(), &tx);
        drop(tx);
        let summary = summary_from(rx.iter().collect()).expect("finished");
        assert_eq!(summary.copied, 3);
        assert!(destination.join("a (2).jpg").is_file());
        assert!(destination.join("a (3).jpg").is_file());
        assert!(destination.join("clip (1).mp4").is_file());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn imports_dropped_files_and_folders_together() {
        let root = temp_dir("dropped");
        let folder = root.join("DCIM");
        let destination = root.join("Pictures").join("Imported");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("clip.mp4"), b"video").unwrap();
        let standalone = root.join("photo.jpg");
        std::fs::write(&standalone, b"jpeg").unwrap();
        let note = root.join("note.txt");
        std::fs::write(&note, b"ignore").unwrap();

        let (tx, rx) = channel();
        run_import(vec![folder, standalone, note], destination.clone(), &tx);
        drop(tx);
        let summary = summary_from(rx.iter().collect()).expect("finished");
        assert_eq!(summary.copied, 2);
        assert_eq!(summary.failed, 0);
        assert!(destination.join("clip.mp4").is_file());
        assert!(destination.join("photo.jpg").is_file());
        assert!(!destination.join("note.txt").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_source_that_contains_destination() {
        let root = temp_dir("guard");
        let pictures = root.join("Pictures");
        let destination = pictures.join("Imported");
        let device = root.join("DCIM");
        std::fs::create_dir_all(&destination).unwrap();
        std::fs::create_dir_all(&device).unwrap();
        assert!(check_source(&pictures, &destination).is_err());
        assert!(check_source(&destination, &destination).is_err());
        assert!(check_source(&root, &destination).is_err());
        assert!(check_source(&device, &destination).is_ok());
        // A trailing separator, as on a drive root, must not bypass the guard.
        let trailing = PathBuf::from(format!("{}\\", root.display()));
        assert!(check_source(&trailing, &destination).is_err());
        let trailing_pictures = PathBuf::from(format!("{}\\", pictures.display()));
        assert!(check_source(&trailing_pictures, &destination).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}

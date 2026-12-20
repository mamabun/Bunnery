//! File clipboard operations and file helpers for gallery actions.

use std::path::{Path, PathBuf};

use crate::import;

#[cfg(windows)]
const CF_HDROP: u32 = 15;
#[cfg(windows)]
const CF_UNICODETEXT: u32 = 13;

/// True when the Windows clipboard holds a list of files.
pub fn clipboard_has_files() -> bool {
    #[cfg(windows)]
    {
        unsafe {
            windows::Win32::System::DataExchange::IsClipboardFormatAvailable(CF_HDROP).is_ok()
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Put files on the Windows clipboard as a file list. When `cut` is true, the
/// preferred drop effect is move.
pub fn copy_paths_to_clipboard(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    if paths.is_empty() {
        return Err("There are no files to copy.".to_string());
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{GlobalFree, HANDLE, POINT};
        use windows::Win32::System::DataExchange::{
            CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
            SetClipboardData,
        };
        use windows::Win32::System::Memory::{
            GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
        };
        use windows::Win32::UI::Shell::DROPFILES;
        use windows::core::{BOOL, PCWSTR};

        const MAX_CLIPBOARD_PATHS: usize = 100_000;
        const MAX_CLIPBOARD_BYTES: usize = 64 * 1024 * 1024;
        if paths.len() > MAX_CLIPBOARD_PATHS {
            return Err("Too many files to copy.".to_string());
        }
        unsafe {
            OpenClipboard(None).map_err(|e| format!("could not open the clipboard: {e}"))?;
            let result = (|| -> Result<(), String> {
                EmptyClipboard().map_err(|e| format!("could not empty the clipboard: {e}"))?;
                let header_size = std::mem::size_of::<DROPFILES>();
                let dropfiles = DROPFILES {
                    pFiles: header_size as u32,
                    pt: POINT { x: 0, y: 0 },
                    fNC: BOOL(0),
                    fWide: BOOL(1),
                };
                let mut wide_paths: Vec<Vec<u16>> = Vec::with_capacity(paths.len());
                let mut data_len = header_size;
                for path in paths {
                    let mut wide: Vec<u16> = path.to_string_lossy().encode_utf16().collect();
                    wide.push(0);
                    let bytes = wide
                        .len()
                        .checked_mul(std::mem::size_of::<u16>())
                        .ok_or_else(|| {
                            "the file list is too large for the clipboard".to_string()
                        })?;
                    data_len = data_len.checked_add(bytes).ok_or_else(|| {
                        "the file list is too large for the clipboard".to_string()
                    })?;
                    if data_len > MAX_CLIPBOARD_BYTES {
                        return Err("the file list is too large for the clipboard".to_string());
                    }
                    wide_paths.push(wide);
                }
                // Final NUL after the last path.
                data_len += std::mem::size_of::<u16>();
                if data_len > MAX_CLIPBOARD_BYTES {
                    return Err("the file list is too large for the clipboard".to_string());
                }
                let hglobal = GlobalAlloc(GMEM_MOVEABLE, data_len)
                    .map_err(|e| format!("could not allocate clipboard memory: {e}"))?;
                let pointer = GlobalLock(hglobal);
                if pointer.is_null() {
                    let _ = GlobalFree(Some(hglobal));
                    return Err("could not lock clipboard memory".to_string());
                }
                (pointer as *mut DROPFILES).write(dropfiles);
                let mut out = (pointer as *mut u8).add(header_size) as *mut u16;
                for wide in &wide_paths {
                    for &unit in wide {
                        out.write(unit);
                        out = out.add(1);
                    }
                }
                out.write(0);
                let _ = GlobalUnlock(hglobal);
                if let Err(e) = SetClipboardData(CF_HDROP, Some(HANDLE(hglobal.0))) {
                    let _ = GlobalFree(Some(hglobal));
                    return Err(format!("could not set the clipboard files: {e}"));
                }

                let format_name = crate::util::wide("Preferred DropEffect");
                let effect_format = RegisterClipboardFormatW(PCWSTR(format_name.as_ptr()));
                if effect_format != 0 {
                    let effect_handle = GlobalAlloc(GMEM_MOVEABLE, 4)
                        .map_err(|e| format!("could not allocate clipboard memory: {e}"))?;
                    let effect_pointer = GlobalLock(effect_handle);
                    if effect_pointer.is_null() {
                        let _ = GlobalFree(Some(effect_handle));
                    } else {
                        *(effect_pointer as *mut u32) = if cut { 2 } else { 1 };
                        let _ = GlobalUnlock(effect_handle);
                        if SetClipboardData(effect_format, Some(HANDLE(effect_handle.0))).is_err() {
                            let _ = GlobalFree(Some(effect_handle));
                        }
                    }
                }
                Ok(())
            })();
            let _ = CloseClipboard();
            result
        }
    }
    #[cfg(not(windows))]
    {
        let _ = cut;
        Err("The file clipboard is only available on Windows.".to_string())
    }
}

/// Read the file list from the Windows clipboard. Returns an empty list when
/// the clipboard does not hold files.
pub fn clipboard_file_paths() -> Result<Vec<PathBuf>, String> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HGLOBAL;
        use windows::Win32::System::DataExchange::{
            CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        };
        use windows::Win32::System::Memory::GlobalSize;
        use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

        const MAX_CLIPBOARD_PATHS: usize = 100_000;
        const MAX_CLIPBOARD_BYTES: usize = 64 * 1024 * 1024;
        const MAX_PATH_UNITS: usize = 32_768;
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP).is_err() {
                return Ok(Vec::new());
            }
            OpenClipboard(None).map_err(|e| format!("could not open the clipboard: {e}"))?;
            let result = (|| -> Result<Vec<PathBuf>, String> {
                let handle = GetClipboardData(CF_HDROP)
                    .map_err(|e| format!("could not read the clipboard files: {e}"))?;
                let hdrop = HDROP(handle.0);
                let size = GlobalSize(HGLOBAL(handle.0));
                if size == 0 || size > MAX_CLIPBOARD_BYTES {
                    return Err("the clipboard file list is too large".to_string());
                }
                let count = DragQueryFileW(hdrop, u32::MAX, None) as usize;
                if count > MAX_CLIPBOARD_PATHS {
                    return Err("the clipboard holds too many files".to_string());
                }
                let mut paths = Vec::new();
                for index in 0..count as u32 {
                    let len = DragQueryFileW(hdrop, index, None) as usize;
                    if len == 0 || len > MAX_PATH_UNITS {
                        continue;
                    }
                    let mut buffer = vec![0u16; len + 1];
                    let copied = DragQueryFileW(hdrop, index, Some(&mut buffer)) as usize;
                    if copied > 0 && copied <= len {
                        paths.push(PathBuf::from(String::from_utf16_lossy(&buffer[..copied])));
                    }
                }
                Ok(paths)
            })();
            let _ = CloseClipboard();
            result
        }
    }
    #[cfg(not(windows))]
    {
        Ok(Vec::new())
    }
}

/// True when the clipboard files were cut (move) instead of copied.
pub fn clipboard_is_cut() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HGLOBAL;
        use windows::Win32::System::DataExchange::{
            CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
            RegisterClipboardFormatW,
        };
        use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
        use windows::core::PCWSTR;

        unsafe {
            let format_name = crate::util::wide("Preferred DropEffect");
            let format = RegisterClipboardFormatW(PCWSTR(format_name.as_ptr()));
            if format == 0 || IsClipboardFormatAvailable(format).is_err() {
                return false;
            }
            if OpenClipboard(None).is_err() {
                return false;
            }
            let result = (|| -> Option<bool> {
                use windows::Win32::System::Memory::GlobalSize;
                let handle = GetClipboardData(format).ok()?;
                let hglobal = HGLOBAL(handle.0);
                if GlobalSize(hglobal) < std::mem::size_of::<u32>() {
                    return None;
                }
                let pointer = GlobalLock(hglobal);
                if pointer.is_null() {
                    return None;
                }
                let effect = *(pointer as *const u32);
                let _ = GlobalUnlock(hglobal);
                Some((effect & 2) != 0)
            })()
            .unwrap_or(false);
            let _ = CloseClipboard();
            result
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Start a native Windows file drag. The call runs the OLE drag loop until the
/// user drops the files or cancels, so other apps receive the files on release.
pub fn start_file_drag(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("There are no files to drag.".to_string());
    }
    #[cfg(windows)]
    {
        use std::mem::ManuallyDrop;
        use std::os::windows::ffi::OsStrExt;
        use windows::Win32::Foundation::{
            DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC,
            E_NOTIMPL, GlobalFree, HGLOBAL, OLE_E_ADVISENOTSUPPORTED, POINT, S_OK,
        };
        use windows::Win32::System::Com::{
            DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl,
            IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
        };
        use windows::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock};
        use windows::Win32::System::Ole::{
            DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, DoDragDrop, IDropSource,
            IDropSource_Impl, OleInitialize, OleUninitialize,
        };
        use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
        use windows::Win32::UI::Shell::{DROPFILES, SHCreateStdEnumFmtEtc};
        use windows::core::{BOOL, Error, HRESULT, Ref, Result, implement};

        const HDROP: FORMATETC = FORMATETC {
            cfFormat: CF_HDROP as u16,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };

        fn is_hdrop(format: *const FORMATETC) -> bool {
            unsafe { format.as_ref() }.is_some_and(|format| {
                format.cfFormat == HDROP.cfFormat
                    && format.dwAspect == HDROP.dwAspect
                    && format.tymed & HDROP.tymed != 0
            })
        }

        fn hdrop_file_list(paths: &[PathBuf]) -> Vec<u16> {
            let mut files = Vec::new();
            for path in paths {
                files.extend(path.as_os_str().encode_wide());
                files.push(0);
            }
            files.push(0);
            files
        }

        #[implement(IDropSource)]
        struct DropSource;

        impl IDropSource_Impl for DropSource_Impl {
            fn QueryContinueDrag(&self, escape_pressed: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
                if escape_pressed.as_bool() {
                    DRAGDROP_S_CANCEL
                } else if keys & MK_LBUTTON == MODIFIERKEYS_FLAGS(0) {
                    DRAGDROP_S_DROP
                } else {
                    S_OK
                }
            }

            fn GiveFeedback(&self, _effect: DROPEFFECT) -> HRESULT {
                DRAGDROP_S_USEDEFAULTCURSORS
            }
        }

        #[implement(IDataObject)]
        struct FileDataObject {
            /// Wide, double-NUL-terminated file list after the DROPFILES header.
            files: Vec<u16>,
        }

        impl FileDataObject {
            fn hdrop(&self) -> Result<HGLOBAL> {
                let header = std::mem::size_of::<DROPFILES>();
                let size = header + std::mem::size_of_val(self.files.as_slice());
                unsafe {
                    let handle = GlobalAlloc(GHND, size)?;
                    let block = GlobalLock(handle).cast::<u8>();
                    if block.is_null() {
                        let error = Error::from_thread();
                        let _ = GlobalFree(Some(handle));
                        return Err(error);
                    }
                    block.cast::<DROPFILES>().write_unaligned(DROPFILES {
                        pFiles: header as u32,
                        pt: POINT { x: 0, y: 0 },
                        fNC: BOOL(0),
                        fWide: BOOL(1),
                    });
                    std::ptr::copy_nonoverlapping(
                        self.files.as_ptr().cast::<u8>(),
                        block.add(header),
                        size - header,
                    );
                    let _ = GlobalUnlock(handle);
                    Ok(handle)
                }
            }
        }

        impl IDataObject_Impl for FileDataObject_Impl {
            fn GetData(&self, format: *const FORMATETC) -> Result<STGMEDIUM> {
                if !is_hdrop(format) {
                    return Err(DV_E_FORMATETC.into());
                }
                Ok(STGMEDIUM {
                    tymed: TYMED_HGLOBAL.0 as u32,
                    u: STGMEDIUM_0 {
                        hGlobal: self.hdrop()?,
                    },
                    pUnkForRelease: ManuallyDrop::new(None),
                })
            }

            fn GetDataHere(&self, format: *const FORMATETC, _medium: *mut STGMEDIUM) -> Result<()> {
                if is_hdrop(format) {
                    return Err(DV_E_FORMATETC.into());
                }
                Err(E_NOTIMPL.into())
            }

            fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
                if is_hdrop(format) {
                    S_OK
                } else {
                    DV_E_FORMATETC
                }
            }

            fn GetCanonicalFormatEtc(
                &self,
                _format: *const FORMATETC,
                _canonical: *mut FORMATETC,
            ) -> HRESULT {
                E_NOTIMPL
            }

            fn SetData(
                &self,
                _format: *const FORMATETC,
                _medium: *const STGMEDIUM,
                _release: BOOL,
            ) -> Result<()> {
                Err(E_NOTIMPL.into())
            }

            fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
                if direction != DATADIR_GET.0 as u32 {
                    return Err(E_NOTIMPL.into());
                }
                unsafe { SHCreateStdEnumFmtEtc(&[HDROP]) }
            }

            fn DAdvise(
                &self,
                _format: *const FORMATETC,
                _advf: u32,
                _sink: Ref<IAdviseSink>,
            ) -> Result<u32> {
                Err(OLE_E_ADVISENOTSUPPORTED.into())
            }

            fn DUnadvise(&self, _connection: u32) -> Result<()> {
                Err(OLE_E_ADVISENOTSUPPORTED.into())
            }

            fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
                Err(OLE_E_ADVISENOTSUPPORTED.into())
            }
        }

        unsafe { OleInitialize(None) }
            .map_err(|e| format!("could not start the file drag: {e}"))?;
        let result: Result<()> = {
            let data: IDataObject = FileDataObject {
                files: hdrop_file_list(paths),
            }
            .into();
            let source: IDropSource = DropSource.into();
            let mut effect = DROPEFFECT_NONE;
            let status = unsafe { DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect) };
            if status == DRAGDROP_S_DROP || status == DRAGDROP_S_CANCEL {
                Ok(())
            } else {
                Err(Error::from_hresult(status))
            }
        };
        unsafe { OleUninitialize() };
        result.map_err(|e| format!("could not drag the files: {e}"))
    }
    #[cfg(not(windows))]
    {
        let _ = paths;
        Err("File drag is only available on Windows.".to_string())
    }
}

/// Read Unicode text from the Windows clipboard, for focused text fields.
pub fn clipboard_text() -> Option<String> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HGLOBAL;
        use windows::Win32::System::DataExchange::{
            CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        };
        use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};

        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
                return None;
            }
            OpenClipboard(None).ok()?;
            let result = (|| -> Option<String> {
                use windows::Win32::System::Memory::GlobalSize;
                const MAX_TEXT_UNITS: usize = 1_000_000;
                let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
                let hglobal = HGLOBAL(handle.0);
                let size = GlobalSize(hglobal);
                if !(2..=(MAX_TEXT_UNITS + 1) * 2).contains(&size) {
                    return None;
                }
                let pointer = GlobalLock(hglobal);
                if pointer.is_null() {
                    return None;
                }
                let wide = pointer as *const u16;
                let max_units = (size / 2).min(MAX_TEXT_UNITS);
                let mut len = 0usize;
                while len < max_units && *wide.add(len) != 0 {
                    len += 1;
                }
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(wide, len));
                let _ = GlobalUnlock(hglobal);
                Some(text)
            })();
            let _ = CloseClipboard();
            result
        }
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Drive or share root that holds `path`, for Recycle Bin checks.
#[cfg(windows)]
fn recycle_root(path: &Path) -> Result<PathBuf, String> {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Err(
            "The Recycle Bin is not available for this location. The file was not deleted."
                .to_string(),
        );
    };
    match prefix.kind() {
        Prefix::Disk(_) => {
            let mut root = PathBuf::from(prefix.as_os_str());
            root.push("\\");
            Ok(root)
        }
        _ => Err(
            "The Recycle Bin is not available for network or device locations. The file was not deleted."
                .to_string(),
        ),
    }
}

/// Check that the drive has a Recycle Bin before asking Windows to recycle a
/// file. This prevents Windows from falling back to a permanent delete.
#[cfg(windows)]
fn recycle_bin_available_for_root(root: &Path) -> Result<(), String> {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::Win32::UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW};
    use windows::core::PCWSTR;

    let label = root.display();
    let wide_root = crate::util::wide(&root.to_string_lossy());
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide_root.as_ptr())) };
    // Accept fixed disks and removable disks. Network, CD-ROM, unknown and
    // ramdisk roots do not have a Recycle Bin.
    let has_bin_location = drive_type == 2 || drive_type == 3;
    if !has_bin_location || !root.join("$Recycle.Bin").is_dir() {
        return Err(format!(
            "The Recycle Bin is not available on {label}. The file was not deleted."
        ));
    }
    let mut info = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    if unsafe { SHQueryRecycleBinW(PCWSTR(wide_root.as_ptr()), &mut info) }.is_err() {
        return Err(format!(
            "The Recycle Bin is not available on {label}. The file was not deleted."
        ));
    }
    Ok(())
}

/// Move one file to the Windows Recycle Bin. Returns a clear error and leaves
/// the file in place when the Recycle Bin is unavailable or the move fails.
pub fn move_to_recycle_bin(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::{
            FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
            SHFILEOPSTRUCTW, SHFileOperationW,
        };
        use windows::core::PCWSTR;

        if !path.is_absolute() {
            return Err(
                "The Recycle Bin is not available for this location. The file was not deleted."
                    .to_string(),
            );
        }
        if !path.is_file() {
            return Err(
                "The file is no longer in its folder. The file was not deleted.".to_string(),
            );
        }
        let root = recycle_root(path)?;
        recycle_bin_available_for_root(&root)?;

        // SHFileOperation needs a double-NUL-terminated list of full paths.
        let mut wide_path: Vec<u16> = path.to_string_lossy().encode_utf16().collect();
        wide_path.push(0);
        wide_path.push(0);
        let mut operation = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: PCWSTR(wide_path.as_ptr()),
            fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_SILENT.0 | FOF_NOERRORUI.0)
                as u16,
            ..Default::default()
        };
        let code = unsafe { SHFileOperationW(&mut operation) };
        if operation.fAnyOperationsAborted.as_bool() {
            return Err(
                "Windows canceled moving the file to the Recycle Bin. The file was not deleted."
                    .to_string(),
            );
        }
        if code != 0 {
            return Err(format!(
                "Windows could not move the file to the Recycle Bin (error {code}). The file was not deleted."
            ));
        }
        if path.exists() {
            return Err(
                "Windows did not move the file to the Recycle Bin. The file is still in its folder."
                    .to_string(),
            );
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Err("The Recycle Bin is only available on Windows.".to_string())
    }
}

/// Copy a file to a folder without overwriting an existing file.
pub fn copy_file(source: &Path, destination: &Path) -> Result<PathBuf, String> {
    import::copy_file(source, destination)
}

/// Move a file to a folder without overwriting an existing file. Falls back to
/// copy and delete when the folder is on another drive.
pub fn move_file(source: &Path, destination: &Path) -> Result<PathBuf, String> {
    let Some(name) = source.file_name() else {
        return Err("missing file name".to_string());
    };
    let target = import::unique_destination(destination, name);
    match std::fs::rename(source, &target) {
        Ok(()) => Ok(target),
        Err(_) => {
            let copied = import::copy_file(source, destination)?;
            std::fs::remove_file(source)
                .map_err(|e| format!("could not remove the original file: {e}"))?;
            Ok(copied)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_and_moves_files_without_overwriting() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_file_ops_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let source_dir = dir.join("source");
        let target_dir = dir.join("target");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&target_dir).unwrap();
        let source = source_dir.join("photo.jpg");
        std::fs::write(&source, b"one").unwrap();
        let copy = copy_file(&source, &target_dir).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"one");
        assert!(source.is_file());
        let moved = move_file(&source, &target_dir).unwrap();
        assert!(moved.is_file());
        assert!(!source.exists());
        assert_ne!(copy, moved);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unavailable_recycle_location_has_clear_error() {
        #[cfg(windows)]
        {
            let err = recycle_root(Path::new(r"\\server\share\photo.jpg")).unwrap_err();
            assert!(err.contains("Recycle Bin"));
            assert!(err.contains("not deleted"));
            let err = recycle_root(Path::new(r"relative\photo.jpg")).unwrap_err();
            assert!(err.contains("Recycle Bin"));
        }
    }
}

//! Extra library folders added by the user. A library can be a local folder,
//! an external drive (flash drive or USB hard disk) or a network share.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryKind {
    Local,
    External,
    Network,
}

impl LibraryKind {
    pub fn label(self) -> &'static str {
        match self {
            LibraryKind::Local => "Local folder",
            LibraryKind::External => "External drive",
            LibraryKind::Network => "Network share",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            LibraryKind::Local => "local",
            LibraryKind::External => "external",
            LibraryKind::Network => "network",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key {
            "external" => LibraryKind::External,
            "network" => LibraryKind::Network,
            _ => LibraryKind::Local,
        }
    }

    /// True when the kind gets a marker on gallery tiles.
    pub fn has_marker(self) -> bool {
        matches!(self, LibraryKind::External | LibraryKind::Network)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Library {
    pub path: PathBuf,
    pub kind: LibraryKind,
}

/// Find the library that holds `path`. Returns the library kind when the
/// path is inside an added library.
pub fn kind_for(libraries: &[Library], path: &Path) -> Option<LibraryKind> {
    let key = crate::util::path_key(path);
    for library in libraries {
        if path_is_under(&key, &library.path) {
            return Some(library.kind);
        }
    }
    None
}

/// True when the normalized path key is the root or inside it.
pub fn key_is_under(key: &str, root: &Path) -> bool {
    path_is_under(key, root)
}

fn path_is_under(key: &str, root: &Path) -> bool {
    let root = crate::util::path_key(root);
    let root = root.trim_end_matches('\\');
    if root.is_empty() {
        return false;
    }
    match key.strip_prefix(root) {
        Some(rest) => rest.is_empty() || rest.starts_with('\\'),
        None => false,
    }
}

/// Detect what kind of folder this is. Network shares are paths that start
/// with two backslashes. Drive letters use the Windows drive type; fixed
/// drives are also checked for a USB connection.
pub fn detect_kind(path: &Path) -> LibraryKind {
    let text = path.to_string_lossy();
    if text.starts_with("\\\\") || text.starts_with("//") {
        return LibraryKind::Network;
    }
    #[cfg(windows)]
    {
        let bytes = text.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
            let root = format!("{}:\\", (bytes[0] as char).to_ascii_uppercase());
            return detect_drive(&root);
        }
    }
    LibraryKind::Local
}

#[cfg(windows)]
fn detect_drive(root: &str) -> LibraryKind {
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_REMOTE: u32 = 4;
    let drive_type = {
        use windows::Win32::Storage::FileSystem::GetDriveTypeW;
        use windows::core::PCWSTR;
        let wide = crate::util::wide(root);
        unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) }
    };
    if drive_type == DRIVE_REMOVABLE {
        return LibraryKind::External;
    }
    if drive_type == DRIVE_REMOTE {
        return LibraryKind::Network;
    }
    if drive_type == 3 && is_usb_drive(root) {
        return LibraryKind::External;
    }
    LibraryKind::Local
}

/// Ask Windows for the bus type of a drive. USB hard disks report themselves
/// as fixed drives, so the drive type alone cannot tell them apart.
#[cfg(windows)]
fn is_usb_drive(root: &str) -> bool {
    use std::ffi::c_void;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::core::PCWSTR;

    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    let device = format!("\\\\.\\{}", root.trim_end_matches('\\'));
    let wide = crate::util::wide(&device);
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };
    let Ok(handle) = handle else {
        return false;
    };
    if handle.is_invalid() {
        return false;
    }
    // STORAGE_PROPERTY_QUERY: StorageDeviceProperty (0), PropertyStandardQuery (0).
    let query = [0u8; 12];
    let mut out = [0u8; 1024];
    let mut returned = 0u32;
    let result = unsafe {
        DeviceIoControl(
            handle,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(query.as_ptr() as *const c_void),
            query.len() as u32,
            Some(out.as_mut_ptr() as *mut c_void),
            out.len() as u32,
            Some(&mut returned),
            None,
        )
    };
    let _ = unsafe { CloseHandle(handle) };
    if result.is_err() || returned < 32 {
        return false;
    }
    // STORAGE_DEVICE_DESCRIPTOR.BusType is at offset 28. BusTypeUsb is 7.
    let bus_type = u32::from_le_bytes([out[28], out[29], out[30], out[31]]);
    bus_type == 7
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_network_paths_and_library_membership() {
        assert_eq!(
            detect_kind(Path::new(r"\\nas\photos\2024")),
            LibraryKind::Network
        );
        let libraries = vec![
            Library {
                path: PathBuf::from(r"C:\Pictures\Trips"),
                kind: LibraryKind::External,
            },
            Library {
                path: PathBuf::from(r"\\nas\share"),
                kind: LibraryKind::Network,
            },
        ];
        assert_eq!(
            kind_for(&libraries, Path::new(r"c:\pictures\trips\day1\a.jpg")),
            Some(LibraryKind::External)
        );
        assert_eq!(
            kind_for(&libraries, Path::new(r"\\NAS\share\b.jpg")),
            Some(LibraryKind::Network)
        );
        // A sibling folder with the same prefix is not inside the library.
        assert_eq!(
            kind_for(&libraries, Path::new(r"C:\Pictures\Trips2\a.jpg")),
            None
        );
    }
}

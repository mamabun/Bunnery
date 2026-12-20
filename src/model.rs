use std::borrow::Cow;
use std::path::PathBuf;

use crate::util::path_key;

/// One photo in the gallery.
#[derive(Clone, Debug)]
pub struct Photo {
    pub path: PathBuf,
    /// EXIF capture time in Unix milliseconds. 0 when unknown.
    pub date_taken: i64,
    /// File modification time in Unix milliseconds.
    pub date_modified: i64,
    pub size: u64,
    pub width: u32,
    pub height: u32,
}

impl Photo {
    /// Normalized (lowercase, backslash) path. Unique per photo on Windows.
    pub fn key(&self) -> String {
        path_key(&self.path)
    }

    /// Stable id derived from the path (case-insensitive, slash-normalized).
    /// Hashes in place so hot loops (indexing, drawing) do not allocate.
    pub fn id(&self) -> u64 {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut push = |byte: u8| {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(PRIME);
        };
        for ch in self.path.to_string_lossy().chars() {
            let ch = if ch == '/' { '\\' } else { ch };
            if ch.is_ascii() {
                push((ch as u8).to_ascii_lowercase());
            } else {
                let mut buffer = [0u8; 4];
                for lowered in ch.to_lowercase() {
                    for &byte in lowered.encode_utf8(&mut buffer).as_bytes() {
                        push(byte);
                    }
                }
            }
        }
        hash
    }

    pub fn file_name(&self) -> Cow<'_, str> {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or(Cow::Borrowed(""))
    }

    /// Time used to place the photo on the timeline. Capture time wins over the
    /// file time when the photo has one.
    pub fn timeline_time(&self) -> i64 {
        if self.date_taken > 0 {
            self.date_taken
        } else {
            self.date_modified
        }
    }
}

//! Photo ratings: favorites (100%) and disliked (0%).
//!
//! Local JPEG and TIFF files keep their rating in the EXIF tags Windows uses:
//! 0x4746 Rating (0-5) and 0x4749 RatingPercent (0-100). A favorite is written
//! as 100%, a disliked photo as 0%, and an unrated photo has both tags removed.
//! Cloud photos and local formats without EXIF support keep the rating in
//! Bunnery's local database instead.

use std::cell::RefCell;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rating {
    Unrated,
    Favorite,
    Disliked,
}

impl Rating {
    /// EXIF RatingPercent value: 100 for a favorite, 0 for disliked, none when unrated.
    pub fn percent(self) -> Option<u16> {
        match self {
            Rating::Favorite => Some(100),
            Rating::Disliked => Some(0),
            Rating::Unrated => None,
        }
    }

    pub fn from_percent(percent: u16) -> Self {
        if percent == 0 {
            Rating::Disliked
        } else if percent >= 88 {
            // 100 is our favorite value; 99 is what Windows writes for five stars.
            Rating::Favorite
        } else {
            Rating::Unrated
        }
    }

    /// Value stored in the local database.
    pub fn to_db(self) -> Option<i64> {
        match self {
            Rating::Favorite => Some(100),
            Rating::Disliked => Some(0),
            Rating::Unrated => None,
        }
    }

    pub fn from_db(value: i64) -> Self {
        if value == 0 {
            Rating::Disliked
        } else if value >= 88 {
            Rating::Favorite
        } else {
            Rating::Unrated
        }
    }
}

const TAG_RATING: u16 = 0x4746;
const TAG_RATING_PERCENT: u16 = 0x4749;
const TYPE_SHORT: u16 = 3;
const TYPE_LONG: u16 = 4;

/// True when Bunnery can read and write EXIF ratings in this file type.
pub fn supports_exif(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("jpg" | "jpeg" | "jfif" | "tif" | "tiff")
    )
}

fn is_tiff(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("tif" | "tiff")
    )
}

// ---------------------------------------------------------------------------
// TIFF helpers (shared by JPEG EXIF segments and TIFF files)
// ---------------------------------------------------------------------------

struct TiffHeader {
    big_endian: bool,
    ifd0: u32,
}

#[derive(Clone)]
struct Entry {
    tag: u16,
    raw: [u8; 12],
}

fn read_u16(bytes: &[u8], offset: usize, big_endian: bool) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(if big_endian {
        u16::from_be_bytes([slice[0], slice[1]])
    } else {
        u16::from_le_bytes([slice[0], slice[1]])
    })
}

fn read_u32(bytes: &[u8], offset: usize, big_endian: bool) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(if big_endian {
        u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]])
    } else {
        u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]])
    })
}

fn write_u16(bytes: &mut [u8], offset: usize, value: u16, big_endian: bool) {
    let data = if big_endian {
        value.to_be_bytes()
    } else {
        value.to_le_bytes()
    };
    bytes[offset..offset + 2].copy_from_slice(&data);
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32, big_endian: bool) {
    let data = if big_endian {
        value.to_be_bytes()
    } else {
        value.to_le_bytes()
    };
    bytes[offset..offset + 4].copy_from_slice(&data);
}

fn tiff_header(tiff: &[u8]) -> Option<TiffHeader> {
    if tiff.len() < 8 {
        return None;
    }
    let big_endian = match &tiff[0..2] {
        b"II" => false,
        b"MM" => true,
        _ => return None,
    };
    if read_u16(tiff, 2, big_endian)? != 42 {
        return None;
    }
    let ifd0 = read_u32(tiff, 4, big_endian)?;
    Some(TiffHeader { big_endian, ifd0 })
}

fn parse_ifd0(tiff: &[u8], header: &TiffHeader) -> Option<(Vec<Entry>, u32)> {
    let offset = header.ifd0 as usize;
    let count = read_u16(tiff, offset, header.big_endian)? as usize;
    if count > 1024 {
        return None;
    }
    let entries_end = offset.checked_add(2 + count * 12 + 4)?;
    if entries_end > tiff.len() {
        return None;
    }
    let mut entries = Vec::with_capacity(count);
    for index in 0..count {
        let start = offset + 2 + index * 12;
        let mut raw = [0u8; 12];
        raw.copy_from_slice(&tiff[start..start + 12]);
        let tag = read_u16(&raw, 0, header.big_endian)?;
        entries.push(Entry { tag, raw });
    }
    let next = read_u32(tiff, offset + 2 + count * 12, header.big_endian)?;
    Some((entries, next))
}

fn entry_value(entry: &Entry, big_endian: bool) -> Option<u16> {
    let ty = read_u16(&entry.raw, 2, big_endian)?;
    let count = read_u32(&entry.raw, 4, big_endian)?;
    if count != 1 {
        return None;
    }
    match ty {
        TYPE_SHORT => read_u16(&entry.raw, 8, big_endian),
        TYPE_LONG => Some(read_u32(&entry.raw, 8, big_endian)? as u16),
        _ => None,
    }
}

fn make_short_entry(tag: u16, value: u16, big_endian: bool) -> Entry {
    let mut raw = [0u8; 12];
    write_u16(&mut raw, 0, tag, big_endian);
    write_u16(&mut raw, 2, TYPE_SHORT, big_endian);
    write_u32(&mut raw, 4, 1, big_endian);
    write_u16(&mut raw, 8, value, big_endian);
    Entry { tag, raw }
}

fn build_entries(old: &[Entry], header: &TiffHeader, rating: Rating) -> Vec<Entry> {
    let mut entries: Vec<Entry> = old
        .iter()
        .filter(|e| e.tag != TAG_RATING && e.tag != TAG_RATING_PERCENT)
        .cloned()
        .collect();
    if let Some(percent) = rating.percent() {
        let stars = if rating == Rating::Favorite { 5 } else { 0 };
        entries.push(make_short_entry(TAG_RATING, stars, header.big_endian));
        entries.push(make_short_entry(
            TAG_RATING_PERCENT,
            percent,
            header.big_endian,
        ));
    }
    entries.sort_by_key(|e| e.tag);
    entries
}

fn serialize_ifd(entries: &[Entry], next: u32, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + entries.len() * 12 + 4);
    let count = entries.len() as u16;
    out.extend_from_slice(&if big_endian {
        count.to_be_bytes()
    } else {
        count.to_le_bytes()
    });
    for entry in entries {
        out.extend_from_slice(&entry.raw);
    }
    out.extend_from_slice(&if big_endian {
        next.to_be_bytes()
    } else {
        next.to_le_bytes()
    });
    out
}

fn write_tiff_rating(tiff: &[u8], rating: Rating) -> Result<Vec<u8>, String> {
    let header = tiff_header(tiff).ok_or_else(|| "invalid TIFF header".to_string())?;
    let (entries, next) =
        parse_ifd0(tiff, &header).ok_or_else(|| "invalid TIFF directory".to_string())?;
    let new_entries = build_entries(&entries, &header, rating);
    let ifd = serialize_ifd(&new_entries, next, header.big_endian);
    let mut out = tiff.to_vec();
    if new_entries.len() == entries.len() {
        // Same number of entries: update the directory in place.
        let offset = header.ifd0 as usize;
        out[offset..offset + ifd.len()].copy_from_slice(&ifd);
    } else {
        // Different size: append the new directory and point the header to it.
        // All existing data keeps its offset, so other tags stay valid.
        if out.len() % 2 == 1 {
            out.push(0);
        }
        let new_offset = out.len() as u32;
        out.extend_from_slice(&ifd);
        write_u32(&mut out, 4, new_offset, header.big_endian);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// JPEG helpers
// ---------------------------------------------------------------------------

/// Find the APP1 Exif segment: (segment start, segment end, TIFF start).
fn find_exif_segment(jpeg: &[u8]) -> Option<(usize, usize, usize)> {
    if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 1 < jpeg.len() {
        if jpeg[i] != 0xFF {
            break;
        }
        let mut m = i + 1;
        while m < jpeg.len() && jpeg[m] == 0xFF {
            m += 1;
        }
        if m >= jpeg.len() {
            break;
        }
        let marker = jpeg[m];
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i = m + 1;
            continue;
        }
        if m + 2 >= jpeg.len() {
            break;
        }
        let length = u16::from_be_bytes([jpeg[m + 1], jpeg[m + 2]]) as usize;
        if length < 2 || m + 1 + length > jpeg.len() {
            break;
        }
        let data_start = m + 3;
        let segment_end = m + 1 + length;
        if marker == 0xE1
            && segment_end - data_start >= 6
            && &jpeg[data_start..data_start + 6] == b"Exif\0\0"
        {
            return Some((i, segment_end, data_start + 6));
        }
        i = segment_end;
    }
    None
}

fn write_jpeg_rating(jpeg: &[u8], rating: Rating) -> Result<Vec<u8>, String> {
    if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
        return Err("not a JPEG file".to_string());
    }
    let (tiff, segment_start, segment_end) = match find_exif_segment(jpeg) {
        Some((start, end, tiff_start)) => {
            let new_tiff = write_tiff_rating(&jpeg[tiff_start..end], rating)?;
            (new_tiff, start, end)
        }
        None => {
            // New little-endian TIFF block with an IFD0 that holds the rating.
            let header = TiffHeader {
                big_endian: false,
                ifd0: 8,
            };
            let entries = build_entries(&[], &header, rating);
            let ifd = serialize_ifd(&entries, 0, false);
            let mut tiff = Vec::with_capacity(8 + ifd.len());
            tiff.extend_from_slice(b"II");
            tiff.extend_from_slice(&42u16.to_le_bytes());
            tiff.extend_from_slice(&8u32.to_le_bytes());
            tiff.extend_from_slice(&ifd);
            (tiff, 2, 2)
        }
    };
    let payload_len = 6 + tiff.len();
    if payload_len + 2 > 0xFFFF {
        return Err("EXIF data is too large".to_string());
    }
    let mut segment = Vec::with_capacity(2 + 2 + payload_len);
    segment.extend_from_slice(&[0xFF, 0xE1]);
    segment.extend_from_slice(&((payload_len + 2) as u16).to_be_bytes());
    segment.extend_from_slice(b"Exif\0\0");
    segment.extend_from_slice(&tiff);
    let mut out = Vec::with_capacity(jpeg.len() - (segment_end - segment_start) + segment.len());
    out.extend_from_slice(&jpeg[..segment_start]);
    out.extend_from_slice(&segment);
    out.extend_from_slice(&jpeg[segment_end..]);
    Ok(out)
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Read the rating directly from a TIFF block inside an open file. `base` is
/// the file offset of the TIFF header (0 for TIFF files, inside APP1 for JPEG).
fn read_tiff_rating_stream(file: &mut File, header_bytes: &[u8; 8], base: u64) -> Rating {
    let big_endian = match &header_bytes[0..2] {
        b"II" => false,
        b"MM" => true,
        _ => return Rating::Unrated,
    };
    if read_u16(header_bytes, 2, big_endian) != Some(42) {
        return Rating::Unrated;
    }
    let Some(ifd0) = read_u32(header_bytes, 4, big_endian) else {
        return Rating::Unrated;
    };
    if file.seek(SeekFrom::Start(base + ifd0 as u64)).is_err() {
        return Rating::Unrated;
    }
    let mut count_bytes = [0u8; 2];
    if file.read_exact(&mut count_bytes).is_err() {
        return Rating::Unrated;
    }
    let count = read_u16(&count_bytes, 0, big_endian).unwrap_or(0) as usize;
    if count > 1024 {
        return Rating::Unrated;
    }
    let mut entries = vec![0u8; count * 12];
    if file.read_exact(&mut entries).is_err() {
        return Rating::Unrated;
    }
    rating_from_raw_entries(&entries, big_endian)
}

fn rating_from_raw_entries(entries: &[u8], big_endian: bool) -> Rating {
    let mut percent = None;
    let mut rating = None;
    for chunk in entries.as_chunks::<12>().0 {
        let tag = read_u16(chunk, 0, big_endian).unwrap_or(0);
        if tag != TAG_RATING && tag != TAG_RATING_PERCENT {
            continue;
        }
        let entry = Entry { tag, raw: *chunk };
        let Some(value) = entry_value(&entry, big_endian) else {
            continue;
        };
        if tag == TAG_RATING_PERCENT {
            percent = Some(value);
        } else {
            rating = Some(value);
        }
    }
    if let Some(value) = percent {
        return Rating::from_percent(value);
    }
    if let Some(value) = rating {
        return match value {
            0 => Rating::Disliked,
            5 => Rating::Favorite,
            _ => Rating::Unrated,
        };
    }
    Rating::Unrated
}

fn read_jpeg_rating_stream(file: &mut File) -> Rating {
    let Ok(file_len) = file.seek(SeekFrom::End(0)) else {
        return Rating::Unrated;
    };
    let mut pos: u64 = 2;
    while pos + 4 <= file_len {
        if file.seek(SeekFrom::Start(pos)).is_err() {
            return Rating::Unrated;
        }
        let mut head = [0u8; 2];
        if file.read_exact(&mut head).is_err() || head[0] != 0xFF {
            return Rating::Unrated;
        }
        let mut marker = head[1];
        let mut consumed: u64 = 2;
        while marker == 0xFF {
            let mut next = [0u8; 1];
            if file.read_exact(&mut next).is_err() || consumed > 64 {
                return Rating::Unrated;
            }
            marker = next[0];
            consumed += 1;
        }
        if marker == 0xD9 || marker == 0xDA {
            return Rating::Unrated;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            pos += consumed;
            continue;
        }
        let mut length_bytes = [0u8; 2];
        if file.read_exact(&mut length_bytes).is_err() {
            return Rating::Unrated;
        }
        let segment_len = u16::from_be_bytes(length_bytes) as u64;
        if segment_len < 2 || pos + consumed + segment_len > file_len {
            return Rating::Unrated;
        }
        let data_start = pos + consumed + 2;
        let data_len = segment_len - 2;
        if marker == 0xE1 && data_len >= 6 {
            if file.seek(SeekFrom::Start(data_start)).is_err() {
                return Rating::Unrated;
            }
            let mut signature = [0u8; 6];
            if file.read_exact(&mut signature).is_err() {
                return Rating::Unrated;
            }
            if &signature == b"Exif\0\0" {
                let base = data_start + 6;
                let mut tiff_header = [0u8; 8];
                if file.seek(SeekFrom::Start(base)).is_err()
                    || file.read_exact(&mut tiff_header).is_err()
                {
                    return Rating::Unrated;
                }
                return read_tiff_rating_stream(file, &tiff_header, base);
            }
        }
        pos = data_start + data_len;
    }
    Rating::Unrated
}

const RATING_HEAD_BUFFER: usize = 4096;

thread_local! {
    static RATING_BUFFER: RefCell<Vec<u8>> = RefCell::new(vec![0u8; RATING_HEAD_BUFFER]);
}

/// Parse a TIFF rating from the start of an in-memory block. Returns `None`
/// when the directory lies past the available bytes and a stream read is needed.
fn rating_from_tiff_buffer(buf: &[u8]) -> Option<Rating> {
    if buf.len() < 8 {
        return None;
    }
    let Some(header) = tiff_header(buf) else {
        return Some(Rating::Unrated);
    };
    let offset = header.ifd0 as usize;
    if offset.checked_add(2)? > buf.len() {
        return None;
    }
    let count = read_u16(buf, offset, header.big_endian)? as usize;
    if count > 1024 {
        return Some(Rating::Unrated);
    }
    let start = offset + 2;
    let end = start.checked_add(count * 12)?;
    let entries = buf.get(start..end)?;
    Some(rating_from_raw_entries(entries, header.big_endian))
}

/// Parse a JPEG rating from an in-memory header. Returns `None` when the
/// marker stream or EXIF directory needs more bytes than the buffer holds.
fn jpeg_rating_from_buffer(buf: &[u8]) -> Option<Rating> {
    if buf.len() < 4 {
        return None;
    }
    if buf[0] != 0xFF || buf[1] != 0xD8 {
        return Some(Rating::Unrated);
    }
    let mut i = 2usize;
    loop {
        if i + 1 >= buf.len() {
            return None;
        }
        if buf[i] != 0xFF {
            return Some(Rating::Unrated);
        }
        let mut m = i + 1;
        while m < buf.len() && buf[m] == 0xFF {
            m += 1;
        }
        if m >= buf.len() {
            return None;
        }
        let marker = buf[m];
        if marker == 0xD9 || marker == 0xDA {
            return Some(Rating::Unrated);
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i = m + 1;
            continue;
        }
        if m + 2 >= buf.len() {
            return None;
        }
        let length = u16::from_be_bytes([buf[m + 1], buf[m + 2]]) as usize;
        if length < 2 {
            return Some(Rating::Unrated);
        }
        let data_start = m + 3;
        let segment_end = m + 1 + length;
        if marker == 0xE1
            && length - 2 >= 6
            && data_start + 6 <= buf.len()
            && &buf[data_start..data_start + 6] == b"Exif\0\0"
        {
            let tiff_start = data_start + 6;
            let available = segment_end.min(buf.len());
            return rating_from_tiff_buffer(&buf[tiff_start..available]);
        }
        if segment_end > buf.len() {
            return None;
        }
        i = segment_end;
    }
}

/// Read the rating from a local file. Returns `Unrated` when the file has no
/// rating or cannot be read. Most files need only one small read of the
/// beginning of the file; uncommon layouts fall back to seeking in the file.
pub fn read_rating(path: &Path) -> Rating {
    let Ok(mut file) = File::open(path) else {
        return Rating::Unrated;
    };
    RATING_BUFFER.with(|cell| {
        let mut buf = cell.borrow_mut();
        let mut n = 0usize;
        while n < buf.len() {
            match file.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(read) => n += read,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        if n < 8 {
            return Rating::Unrated;
        }
        let head = &buf[..n];
        if &head[0..2] == b"II" || &head[0..2] == b"MM" {
            if let Some(rating) = rating_from_tiff_buffer(head) {
                return rating;
            }
            let header: [u8; 8] = head[0..8].try_into().expect("eight header bytes");
            return read_tiff_rating_stream(&mut file, &header, 0);
        }
        if head[0] == 0xFF && head[1] == 0xD8 {
            if let Some(rating) = jpeg_rating_from_buffer(head) {
                return rating;
            }
            return read_jpeg_rating_stream(&mut file);
        }
        Rating::Unrated
    })
}

/// Write the rating to a local JPEG or TIFF file. The file's modified time is
/// kept, so the timeline and thumbnail cache do not change.
pub fn write_rating(path: &Path, rating: Rating) -> Result<(), String> {
    if !supports_exif(path) {
        return Err("this file type does not support EXIF ratings".to_string());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let original_modified = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
    let new_bytes = if is_tiff(path) {
        write_tiff_rating(&bytes, rating)?
    } else {
        write_jpeg_rating(&bytes, rating)?
    };
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("jpg")
        .to_ascii_lowercase();
    let tmp = path.with_extension(format!("{extension}.bunnery.tmp"));
    std::fs::write(&tmp, &new_bytes).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    if let Some(modified) = original_modified
        && let Ok(file) = std::fs::OpenOptions::new().write(true).open(path)
    {
        let _ = file.set_modified(modified);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_jpeg(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("bunnery_rating_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let image = image::RgbImage::from_fn(8, 8, |x, y| {
            image::Rgb([(x * 30) as u8, (y * 30) as u8, 120])
        });
        image.save(&path).unwrap();
        path
    }

    #[test]
    fn jpeg_rating_round_trip() {
        let path = temp_jpeg("roundtrip.jpg");
        assert_eq!(read_rating(&path), Rating::Unrated);

        // Little-endian EXIF entries: RatingPercent tag 0x4749 = 100, Rating 0x4746 = 5.
        let favorite_percent = [
            0x49, 0x47, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x64, 0x00, 0x00, 0x00,
        ];
        let favorite_stars = [
            0x46, 0x47, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00,
        ];
        let disliked_percent = [
            0x49, 0x47, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let disliked_stars = [
            0x46, 0x47, 0x03, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];

        write_rating(&path, Rating::Favorite).unwrap();
        assert_eq!(read_rating(&path), Rating::Favorite);
        // The image must still decode after the EXIF edit.
        assert!(image::image_dimensions(&path).is_ok());
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.windows(12).any(|w| w == favorite_percent));
        assert!(bytes.windows(12).any(|w| w == favorite_stars));

        write_rating(&path, Rating::Disliked).unwrap();
        assert_eq!(read_rating(&path), Rating::Disliked);
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.windows(12).any(|w| w == disliked_percent));
        assert!(bytes.windows(12).any(|w| w == disliked_stars));

        write_rating(&path, Rating::Unrated).unwrap();
        assert_eq!(read_rating(&path), Rating::Unrated);
        assert!(image::image_dimensions(&path).is_ok());
        // The newest directory has no rating tags, so no RatingPercent entry exists.
        let bytes = std::fs::read(&path).unwrap();
        let (_, segment_end, tiff_start) = find_exif_segment(&bytes).unwrap();
        let tiff = &bytes[tiff_start..segment_end];
        let header = tiff_header(tiff).unwrap();
        let (entries, next) = parse_ifd0(tiff, &header).unwrap();
        assert_eq!(next, 0);
        assert!(
            entries
                .iter()
                .all(|e| e.tag != TAG_RATING && e.tag != TAG_RATING_PERCENT)
        );

        write_rating(&path, Rating::Favorite).unwrap();
        assert_eq!(read_rating(&path), Rating::Favorite);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rating_percent_values() {
        assert_eq!(Rating::Favorite.percent(), Some(100));
        assert_eq!(Rating::Disliked.percent(), Some(0));
        assert_eq!(Rating::Unrated.percent(), None);
        assert_eq!(Rating::from_percent(100), Rating::Favorite);
        assert_eq!(Rating::from_percent(99), Rating::Favorite);
        assert_eq!(Rating::from_percent(0), Rating::Disliked);
        assert_eq!(Rating::from_percent(50), Rating::Unrated);
    }
}

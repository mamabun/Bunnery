//! Minimal Adobe Photoshop (PSD) reader.
//!
//! Photoshop files store the flattened picture as four planar channels with
//! raw, PackBits RLE or ZIP compression. We read the 8-bit RGB, grayscale,
//! indexed and CMYK composites. PSD has no codec in Windows or in the `image`
//! crate, so this small reader fills that gap. If the composite cannot be
//! read, the preview JPEG that Photoshop embeds in the file is used.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use image::{DynamicImage, RgbaImage};

const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_IMAGE_PIXELS: u64 = 50_000_000;
const MAX_PREVIEW_BYTES: usize = 64 * 1024 * 1024;
const MAX_PREVIEW_SIDE: u32 = 8192;
const MAX_PREVIEW_DECODED_BYTES: u64 = 128 * 1024 * 1024;
const MAX_PLANE_BYTES: usize = 384 * 1024 * 1024;
const MAX_RLE_ROW_COUNTS: usize = 16_000_000;
const MAX_ZIP_BYTES: usize = 256 * 1024 * 1024;

/// Read the picture size from the 26-byte PSD header.
pub fn image_dimensions(path: &Path) -> Option<(u32, u32)> {
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; 26];
    file.read_exact(&mut header).ok()?;
    if &header[0..4] != b"8BPS" {
        return None;
    }
    let version = u16::from_be_bytes([header[4], header[5]]);
    if version != 1 {
        return None;
    }
    let height = u32::from_be_bytes([header[14], header[15], header[16], header[17]]);
    let width = u32::from_be_bytes([header[18], header[19], header[20], header[21]]);
    (width > 0 && height > 0 && (width as u64 * height as u64) <= MAX_IMAGE_PIXELS)
        .then_some((width, height))
}

pub fn decode_image(path: &Path) -> Result<DynamicImage, String> {
    let _heavy = crate::thumbs::HEAVY_DECODE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let file = File::open(path).map_err(|e| e.to_string())?;
    let file_len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    if file_len > MAX_FILE_BYTES {
        return Err("the PSD file is too large".to_string());
    }
    let mut reader = BufReader::with_capacity(1 << 20, file);
    let mut header = [0u8; 26];
    reader.read_exact(&mut header).map_err(|e| e.to_string())?;
    if &header[0..4] != b"8BPS" {
        return Err("not a Photoshop file".to_string());
    }
    let version = u16::from_be_bytes([header[4], header[5]]);
    if version != 1 {
        return Err("large document PSD files are not supported".to_string());
    }
    let channels = u16::from_be_bytes([header[12], header[13]]) as usize;
    let height = u32::from_be_bytes([header[14], header[15], header[16], header[17]]);
    let width = u32::from_be_bytes([header[18], header[19], header[20], header[21]]);
    let depth = u16::from_be_bytes([header[22], header[23]]);
    let mode = u16::from_be_bytes([header[24], header[25]]);
    if width == 0 || height == 0 {
        return Err("the PSD has no pixels".to_string());
    }
    if depth != 8 {
        return Err(format!("{depth}-bit PSD files are not supported"));
    }
    if width as u64 * height as u64 > MAX_IMAGE_PIXELS {
        return Err("the PSD image is too large".to_string());
    }

    // Color mode data (indexed palette).
    let color_len = read_u32(&mut reader)? as usize;
    let mut palette = Vec::new();
    if mode == 2 && color_len >= 768 {
        palette.resize(768, 0);
        reader.read_exact(&mut palette).map_err(|e| e.to_string())?;
        skip(&mut reader, (color_len - 768) as u64)?;
    } else {
        skip(&mut reader, color_len as u64)?;
    }

    // Image resources: keep the embedded JPEG preview as a fallback.
    let resources_len = read_u32(&mut reader)? as u64;
    let resources_end = reader
        .stream_position()
        .map_err(|e| e.to_string())?
        .saturating_add(resources_len);
    let mut preview_jpeg: Option<Vec<u8>> = None;
    let mut resource_count = 0usize;
    while reader.stream_position().unwrap_or(resources_end) + 12 <= resources_end {
        resource_count += 1;
        if resource_count > 4096 {
            return Err("the PSD has too many image resources".to_string());
        }
        let mut sig = [0u8; 4];
        if reader.read_exact(&mut sig).is_err() || &sig != b"8BIM" {
            break;
        }
        let id = read_u16(&mut reader)?;
        let mut name_len = [0u8; 1];
        reader
            .read_exact(&mut name_len)
            .map_err(|e| e.to_string())?;
        skip(&mut reader, name_len[0] as u64)?;
        if (name_len[0] as usize + 1) % 2 == 1 {
            skip(&mut reader, 1)?;
        }
        let data_len = read_u32(&mut reader)? as u64;
        let data_start = reader.stream_position().map_err(|e| e.to_string())?;
        if (id == 1033 || id == 1036) && data_len >= 28 {
            let mut info = [0u8; 28];
            reader.read_exact(&mut info).map_err(|e| e.to_string())?;
            let format = u32::from_be_bytes([info[0], info[1], info[2], info[3]]);
            let compressed = u32::from_be_bytes([info[20], info[21], info[22], info[23]]) as usize;
            if format == 1
                && compressed > 0
                && compressed <= MAX_PREVIEW_BYTES
                && compressed as u64 <= data_len - 28
                && data_start + compressed as u64 <= file_len
            {
                let mut jpeg = vec![0u8; compressed];
                reader.read_exact(&mut jpeg).map_err(|e| e.to_string())?;
                preview_jpeg = Some(jpeg);
            }
        }
        reader
            .seek(SeekFrom::Start(data_start + data_len + (data_len % 2)))
            .map_err(|e| e.to_string())?;
    }
    let after_resources = reader.stream_position().unwrap_or(resources_end);
    if after_resources < resources_end {
        skip(&mut reader, resources_end - after_resources)?;
    }

    // Layer and mask information is not needed for the flattened picture.
    let layers_len = read_u32(&mut reader)? as u64;
    skip(&mut reader, layers_len)?;
    let compression = read_u16(&mut reader)?;

    let required = match mode {
        0..=2 => 1,
        3 => 3,
        4 => 4,
        _ => {
            return Err(format!(
                "PSD color mode {mode} is not supported (RGB, CMYK, grayscale and indexed are supported)"
            ));
        }
    };
    if channels < required || channels > 24 {
        return Err("the PSD has an unsupported channel layout".to_string());
    }

    let result = (|| -> Result<DynamicImage, String> {
        let planes = read_planes(&mut reader, width, height, channels, compression, mode)?;
        // Some PSD files have hidden layers over a flat white composite.
        // The embedded preview still shows the picture, so prefer it there.
        let flat = planes.iter().all(|plane| {
            let first = plane[0];
            plane.iter().all(|&value| value == first)
        });
        if flat
            && let Some(jpeg) = preview_jpeg.as_deref()
            && let Some(preview) = decode_preview_jpeg(jpeg)
        {
            return Ok(preview);
        }
        let pixel_count = width as usize * height as usize;
        let mut rgba = vec![0u8; pixel_count * 4];
        match mode {
            3 => {
                let (r, g, b) = (&planes[0], &planes[1], &planes[2]);
                for i in 0..pixel_count {
                    rgba[i * 4] = r[i];
                    rgba[i * 4 + 1] = g[i];
                    rgba[i * 4 + 2] = b[i];
                    rgba[i * 4 + 3] = 255;
                }
            }
            4 => {
                // Photoshop stores CMYK channel values inverted: 255 means no
                // ink. Convert to RGB with the usual ink formula.
                let (c, m, y, k) = (&planes[0], &planes[1], &planes[2], &planes[3]);
                for i in 0..pixel_count {
                    let c = c[i] as u32;
                    let m = m[i] as u32;
                    let y = y[i] as u32;
                    let k = k[i] as u32;
                    rgba[i * 4] = ((c * k + 127) / 255) as u8;
                    rgba[i * 4 + 1] = ((m * k + 127) / 255) as u8;
                    rgba[i * 4 + 2] = ((y * k + 127) / 255) as u8;
                    rgba[i * 4 + 3] = 255;
                }
            }
            1 => {
                let gray = &planes[0];
                for i in 0..pixel_count {
                    let v = gray[i];
                    rgba[i * 4] = v;
                    rgba[i * 4 + 1] = v;
                    rgba[i * 4 + 2] = v;
                    rgba[i * 4 + 3] = 255;
                }
            }
            2 => {
                if palette.is_empty() {
                    return Err("the indexed PSD has no palette".to_string());
                }
                let indices = &planes[0];
                for i in 0..pixel_count {
                    let index = indices[i] as usize % 256;
                    rgba[i * 4] = palette[index * 3];
                    rgba[i * 4 + 1] = palette[index * 3 + 1];
                    rgba[i * 4 + 2] = palette[index * 3 + 2];
                    rgba[i * 4 + 3] = 255;
                }
            }
            0 => {
                // One bit per pixel, rows padded to whole bytes.
                let row_bytes = (width as usize).div_ceil(8);
                let data = &planes[0];
                for y in 0..height as usize {
                    for x in 0..width as usize {
                        let byte = data.get(y * row_bytes + x / 8).copied().unwrap_or(0);
                        let bit = (byte >> (7 - (x % 8))) & 1;
                        let v = if bit == 1 { 255 } else { 0 };
                        let i = (y * width as usize + x) * 4;
                        rgba[i] = v;
                        rgba[i + 1] = v;
                        rgba[i + 2] = v;
                        rgba[i + 3] = 255;
                    }
                }
            }
            _ => unreachable!(),
        }
        RgbaImage::from_raw(width, height, rgba)
            .map(DynamicImage::ImageRgba8)
            .ok_or_else(|| "the PSD pixel data does not fit the image size".to_string())
    })();

    match result {
        Ok(image) => Ok(image),
        Err(error) => {
            if let Some(jpeg) = preview_jpeg
                && let Some(preview) = decode_preview_jpeg(&jpeg)
            {
                return Ok(preview);
            }
            Err(error)
        }
    }
}

fn decode_preview_jpeg(jpeg: &[u8]) -> Option<DynamicImage> {
    let (width, height) =
        image::ImageReader::with_format(std::io::Cursor::new(jpeg), image::ImageFormat::Jpeg)
            .into_dimensions()
            .ok()?;
    if width == 0 || height == 0 || width > MAX_PREVIEW_SIDE || height > MAX_PREVIEW_SIDE {
        return None;
    }
    let bytes = (width as u64).checked_mul(height as u64)?.checked_mul(4)?;
    if bytes > MAX_PREVIEW_DECODED_BYTES {
        return None;
    }
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(jpeg), image::ImageFormat::Jpeg);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_PREVIEW_SIDE);
    limits.max_image_height = Some(MAX_PREVIEW_SIDE);
    limits.max_alloc = Some(MAX_PREVIEW_DECODED_BYTES);
    reader.limits(limits);
    reader.decode().ok()
}

fn read_u16<R: Read>(reader: &mut R) -> Result<u16, String> {
    let mut bytes = [0u8; 2];
    reader
        .read_exact(&mut bytes)
        .map_err(|e| format!("could not read the PSD: {e}"))?;
    Ok(u16::from_be_bytes(bytes))
}

fn read_u32<R: Read>(reader: &mut R) -> Result<u32, String> {
    let mut bytes = [0u8; 4];
    reader
        .read_exact(&mut bytes)
        .map_err(|e| format!("could not read the PSD: {e}"))?;
    Ok(u32::from_be_bytes(bytes))
}

fn skip<R: Seek>(reader: &mut R, bytes: u64) -> Result<(), String> {
    reader
        .seek(SeekFrom::Current(bytes as i64))
        .map(|_| ())
        .map_err(|e| format!("could not skip part of the PSD: {e}"))
}

/// Read the planar channel data into one byte per pixel for each channel.
fn read_planes<R: Read>(
    reader: &mut R,
    width: u32,
    height: u32,
    channels: usize,
    compression: u16,
    mode: u16,
) -> Result<Vec<Vec<u8>>, String> {
    let (w, h) = (width as usize, height as usize);
    // Bitmap mode stores one bit per pixel with each row padded to whole bytes.
    let row_bytes = if mode == 0 { w.div_ceil(8) } else { w };
    let plane_size = row_bytes
        .checked_mul(h)
        .ok_or_else(|| "the PSD image is too large".to_string())?;
    let total_plane_bytes = plane_size
        .checked_mul(channels)
        .ok_or_else(|| "the PSD image is too large".to_string())?;
    if total_plane_bytes > MAX_PLANE_BYTES {
        return Err("the PSD channel data is too large".to_string());
    }
    match compression {
        0 => {
            let mut planes = Vec::with_capacity(channels);
            for _ in 0..channels {
                let mut plane = vec![0u8; plane_size];
                reader
                    .read_exact(&mut plane)
                    .map_err(|e| format!("could not read the PSD image: {e}"))?;
                planes.push(plane);
            }
            Ok(planes)
        }
        1 => {
            // Row byte counts for every channel, then PackBits rows.
            let row_count_entries = channels
                .checked_mul(h)
                .ok_or_else(|| "the PSD has too many RLE rows".to_string())?;
            if row_count_entries > MAX_RLE_ROW_COUNTS {
                return Err("the PSD has too many RLE rows".to_string());
            }
            let mut row_counts = vec![0u16; row_count_entries];
            for count in row_counts.iter_mut() {
                *count = read_u16(reader)?;
            }
            let mut planes = Vec::with_capacity(channels);
            let mut compressed = Vec::new();
            let mut row = vec![0u8; row_bytes];
            for channel in 0..channels {
                let mut plane = vec![0u8; plane_size];
                for y in 0..h {
                    let count = row_counts[channel * h + y] as usize;
                    if count == 0 {
                        // An empty row stays zero.
                        continue;
                    }
                    compressed.resize(count, 0);
                    reader
                        .read_exact(&mut compressed)
                        .map_err(|e| format!("could not read the PSD image: {e}"))?;
                    decode_packbits_row(&compressed, &mut row)?;
                    plane[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(&row);
                }
                planes.push(plane);
            }
            Ok(planes)
        }
        2 | 3 => {
            // Consecutive zlib streams, one per channel.
            let mut data = Vec::new();
            reader
                .take(MAX_ZIP_BYTES as u64 + 1)
                .read_to_end(&mut data)
                .map_err(|e| format!("could not read the PSD image: {e}"))?;
            if data.len() > MAX_ZIP_BYTES {
                return Err("the PSD ZIP data is too large".to_string());
            }
            let mut offset = 0usize;
            let mut planes = Vec::with_capacity(channels);
            for _ in 0..channels {
                if offset >= data.len() {
                    return Err("the PSD ZIP image data ended early".to_string());
                }
                let mut decoder = flate2::bufread::ZlibDecoder::new(&data[offset..]);
                let mut plane = vec![0u8; plane_size];
                decoder
                    .read_exact(&mut plane)
                    .map_err(|e| format!("could not decompress the PSD image: {e}"))?;
                let consumed = decoder.total_in() as usize;
                if consumed == 0 {
                    return Err("could not decompress the PSD image".to_string());
                }
                offset += consumed;
                if compression == 3 {
                    // ZIP with prediction stores horizontal differences.
                    for y in 0..h {
                        let start = y * row_bytes;
                        for x in 1..row_bytes {
                            plane[start + x] = plane[start + x].wrapping_add(plane[start + x - 1]);
                        }
                    }
                }
                planes.push(plane);
            }
            Ok(planes)
        }
        other => Err(format!("PSD compression mode {other} is not supported")),
    }
}

/// Decode one PackBits row into exactly `out.len()` bytes.
fn decode_packbits_row(data: &[u8], out: &mut [u8]) -> Result<(), String> {
    let mut src = 0usize;
    let mut dst = 0usize;
    while dst < out.len() {
        if src >= data.len() {
            return Err("the PSD RLE row ended early".to_string());
        }
        let control = data[src] as i8;
        src += 1;
        if control >= 0 {
            let count = control as usize + 1;
            if src + count > data.len() || dst + count > out.len() {
                return Err("the PSD RLE row is too long".to_string());
            }
            out[dst..dst + count].copy_from_slice(&data[src..src + count]);
            src += count;
            dst += count;
        } else if control != -128 {
            let count = (1 - control as i32) as usize;
            if src >= data.len() || dst + count > out.len() {
                return Err("the PSD RLE repeat is too long".to_string());
            }
            let value = data[src];
            src += 1;
            out[dst..dst + count].fill(value);
            dst += count;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packbits_rows_decode_literals_and_repeats() {
        let mut out = [0u8; 8];
        // 2 literal bytes, then 5 copies of 7, then 1 literal byte.
        decode_packbits_row(&[1, 10, 20, 0xfc, 7, 0, 99], &mut out).unwrap();
        assert_eq!(out, [10, 20, 7, 7, 7, 7, 7, 99]);
        assert!(decode_packbits_row(&[5, 1], &mut out).is_err());
    }

    #[test]
    fn decodes_bitmap_psd() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_psd_bitmap_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bitmap.psd");
        let mut data = Vec::new();
        data.extend_from_slice(b"8BPS");
        data.extend_from_slice(&1u16.to_be_bytes());
        data.extend_from_slice(&[0u8; 6]);
        data.extend_from_slice(&1u16.to_be_bytes()); // channels
        data.extend_from_slice(&2u32.to_be_bytes()); // height
        data.extend_from_slice(&5u32.to_be_bytes()); // width
        data.extend_from_slice(&8u16.to_be_bytes()); // depth
        data.extend_from_slice(&0u16.to_be_bytes()); // bitmap mode
        data.extend_from_slice(&0u32.to_be_bytes()); // color mode data
        data.extend_from_slice(&0u32.to_be_bytes()); // image resources
        data.extend_from_slice(&0u32.to_be_bytes()); // layers and masks
        data.extend_from_slice(&0u16.to_be_bytes()); // raw compression
        data.push(0b1010_1000);
        data.push(0b0101_0000);
        std::fs::write(&path, &data).unwrap();

        let image = decode_image(&path).expect("bitmap PSD decode");
        let rgba = image.to_rgba8();
        let white = [255, 255, 255, 255];
        let black = [0, 0, 0, 255];
        assert_eq!(rgba.get_pixel(0, 0).0, white);
        assert_eq!(rgba.get_pixel(1, 0).0, black);
        assert_eq!(rgba.get_pixel(4, 0).0, white);
        assert_eq!(rgba.get_pixel(0, 1).0, black);
        assert_eq!(rgba.get_pixel(1, 1).0, white);
        assert_eq!(rgba.get_pixel(4, 1).0, black);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn oversized_psd(channels: u16, compression: u16) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(b"8BPS");
        data.extend_from_slice(&1u16.to_be_bytes());
        data.extend_from_slice(&[0u8; 6]);
        data.extend_from_slice(&channels.to_be_bytes());
        data.extend_from_slice(&49_000_000u32.to_be_bytes()); // height
        data.extend_from_slice(&1u32.to_be_bytes()); // width
        data.extend_from_slice(&8u16.to_be_bytes()); // depth
        data.extend_from_slice(&3u16.to_be_bytes()); // RGB mode
        data.extend_from_slice(&0u32.to_be_bytes()); // color mode data
        data.extend_from_slice(&0u32.to_be_bytes()); // image resources
        data.extend_from_slice(&0u32.to_be_bytes()); // layers and masks
        data.extend_from_slice(&compression.to_be_bytes());
        data
    }

    #[test]
    fn rejects_huge_dimensions() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_psd_huge_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("huge.psd");
        let mut data = Vec::new();
        data.extend_from_slice(b"8BPS");
        data.extend_from_slice(&1u16.to_be_bytes());
        data.extend_from_slice(&[0u8; 6]);
        data.extend_from_slice(&3u16.to_be_bytes());
        data.extend_from_slice(&50_000_001u32.to_be_bytes());
        data.extend_from_slice(&1u32.to_be_bytes());
        data.extend_from_slice(&8u16.to_be_bytes());
        data.extend_from_slice(&3u16.to_be_bytes());
        data.extend_from_slice(&0u32.to_be_bytes());
        data.extend_from_slice(&0u32.to_be_bytes());
        data.extend_from_slice(&0u32.to_be_bytes());
        data.extend_from_slice(&0u16.to_be_bytes());
        std::fs::write(&path, &data).unwrap();
        let error = decode_image(&path).unwrap_err();
        assert!(error.contains("image is too large"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_too_many_image_resources() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_psd_resources_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("resources.psd");
        let mut data = Vec::new();
        data.extend_from_slice(b"8BPS");
        data.extend_from_slice(&1u16.to_be_bytes());
        data.extend_from_slice(&[0u8; 6]);
        data.extend_from_slice(&1u16.to_be_bytes()); // channels
        data.extend_from_slice(&1u32.to_be_bytes()); // height
        data.extend_from_slice(&1u32.to_be_bytes()); // width
        data.extend_from_slice(&8u16.to_be_bytes()); // depth
        data.extend_from_slice(&1u16.to_be_bytes()); // grayscale mode
        data.extend_from_slice(&0u32.to_be_bytes()); // color mode data
        data.extend_from_slice(&(4097u32 * 12).to_be_bytes()); // image resources length
        for _ in 0..4097 {
            data.extend_from_slice(b"8BIM");
            data.extend_from_slice(&1000u16.to_be_bytes());
            data.push(0); // empty Pascal name
            data.push(0); // name padding
            data.extend_from_slice(&0u32.to_be_bytes()); // resource data length
        }
        std::fs::write(&path, &data).unwrap();
        let error = decode_image(&path).unwrap_err();
        assert!(error.contains("too many image resources"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ignores_huge_preview_length() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_psd_preview_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("preview.psd");
        let mut data = Vec::new();
        data.extend_from_slice(b"8BPS");
        data.extend_from_slice(&1u16.to_be_bytes());
        data.extend_from_slice(&[0u8; 6]);
        data.extend_from_slice(&1u16.to_be_bytes()); // channels
        data.extend_from_slice(&1u32.to_be_bytes()); // height
        data.extend_from_slice(&1u32.to_be_bytes()); // width
        data.extend_from_slice(&8u16.to_be_bytes()); // depth
        data.extend_from_slice(&1u16.to_be_bytes()); // grayscale mode
        data.extend_from_slice(&0u32.to_be_bytes()); // color mode data
        let data_len: u32 = 0x7FFF_FFF0;
        let compressed: u32 = 0x7FFF_FFD0;
        data.extend_from_slice(&(12 + data_len).to_be_bytes()); // image resources length
        data.extend_from_slice(b"8BIM");
        data.extend_from_slice(&1033u16.to_be_bytes()); // JPEG preview resource
        data.push(0); // empty Pascal name
        data.push(0); // name padding
        data.extend_from_slice(&data_len.to_be_bytes());
        let mut info = [0u8; 28];
        info[0..4].copy_from_slice(&1u32.to_be_bytes()); // JPEG format
        info[20..24].copy_from_slice(&compressed.to_be_bytes());
        data.extend_from_slice(&info);
        std::fs::write(&path, &data).unwrap();

        let error = decode_image(&path).unwrap_err();
        assert!(error.contains("could not read the PSD"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_oversized_channel_data() {
        let dir =
            std::env::temp_dir().join(format!("bunnery_psd_channels_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("channels.psd");
        std::fs::write(&path, oversized_psd(24, 0)).unwrap();
        let error = decode_image(&path).unwrap_err();
        assert!(error.contains("channel data is too large"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_oversized_rle_row_counts() {
        let dir = std::env::temp_dir().join(format!("bunnery_psd_rle_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rle.psd");
        std::fs::write(&path, oversized_psd(4, 1)).unwrap();
        let error = decode_image(&path).unwrap_err();
        assert!(error.contains("too many RLE rows"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "reads PSD files from BUNNERY_TEST_PICTURES"]
    fn live_decodes_psd_files() {
        let Some(root) = crate::util::test_pictures_dir() else {
            eprintln!("BUNNERY_TEST_PICTURES is not set; skipping");
            return;
        };
        let mut checked = 0;
        for entry in walkdir::WalkDir::new(root).into_iter().flatten() {
            let path = entry.path();
            if !entry.file_type().is_file() || !crate::util::is_psd_path(path) {
                continue;
            }
            let dims = image_dimensions(path).expect("PSD dimensions");
            let image = decode_image(path).expect("PSD decode");
            assert_eq!((image.width(), image.height()), dims, "{}", path.display());
            checked += 1;
        }
        assert!(checked > 0, "no PSD files found in BUNNERY_TEST_PICTURES");
    }
}

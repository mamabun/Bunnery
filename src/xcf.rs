//! Minimal GIMP XCF reader.
//!
//! GIMP stores a picture as a stack of layers. Each layer is a grid of 64x64
//! pixel tiles, with its own colour (RLE, zlib or raw). This reader composites
//! the visible 8-bit RGB/RGBA layers, applying layer offsets, opacity, layer
//! masks and common blend modes, so XCF files can have thumbnails and open in
//! the viewer without GIMP installed.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use flate2::read::ZlibDecoder;
use image::{DynamicImage, RgbaImage};

const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_IMAGE_PIXELS: u64 = 50_000_000;
const MAX_TOTAL_TILES: usize = 65_536;

/// Read the picture size from the XCF header (the first 26 bytes).
pub fn image_dimensions(path: &Path) -> Option<(u32, u32)> {
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut header = [0u8; 26];
    file.read_exact(&mut header).ok()?;
    if &header[0..9] != b"gimp xcf " || header[13] != 0 {
        return None;
    }
    let tag = &header[9..13];
    if tag != b"file" && !(tag[0] == b'v' && tag[1..].iter().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let width = u32::from_be_bytes([header[14], header[15], header[16], header[17]]);
    let height = u32::from_be_bytes([header[18], header[19], header[20], header[21]]);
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
        return Err("the XCF file is too large".to_string());
    }
    let mut data = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if data.len() as u64 > MAX_FILE_BYTES {
        return Err("the XCF file is too large".to_string());
    }
    decode_bytes(&data)
}

fn decode_bytes(data: &[u8]) -> Result<DynamicImage, String> {
    if data.len() as u64 > MAX_FILE_BYTES {
        return Err("the XCF file is too large".to_string());
    }
    if data.len() < 26 || &data[0..9] != b"gimp xcf " || data[13] != 0 {
        return Err("not a GIMP XCF file".to_string());
    }
    let tag = &data[9..13];
    let version: u32 = if tag == b"file" {
        0
    } else if tag[0] == b'v' && tag[1..].iter().all(|b| b.is_ascii_digit()) {
        std::str::from_utf8(&tag[1..])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| "invalid XCF version".to_string())?
    } else {
        return Err("not a GIMP XCF file".to_string());
    };
    let off_size = if version >= 11 { 8 } else { 4 };
    let mut r = Reader::new(data, 14, off_size);
    let width = r.u32()?;
    let height = r.u32()?;
    let base_type = r.u32()?;
    let precision = if version >= 4 { Some(r.u32()?) } else { None };
    if width == 0 || height == 0 {
        return Err("the XCF has no pixels".to_string());
    }
    let linear = match precision {
        None => false,
        Some(p) => match version {
            4 => match p {
                0 => false,
                _ => return Err(format!("{p} XCF precision is not supported (only 8-bit)")),
            },
            _ => match p {
                100 => true,
                150 | 175 => false,
                _ => return Err(format!("{p} XCF precision is not supported (only 8-bit)")),
            },
        },
    };
    if base_type != 0 && base_type != 1 {
        return Err("only RGB and grayscale XCF images are supported".to_string());
    }
    if width as u64 * height as u64 > MAX_IMAGE_PIXELS {
        return Err("the XCF image is too large".to_string());
    }

    // Image properties: we only need the tile compression method.
    let mut compression = 1u32;
    let mut property_count = 0usize;
    loop {
        let prop_type = r.u32()?;
        let size = r.u32()? as usize;
        if prop_type == 0 {
            break;
        }
        property_count += 1;
        if property_count > 4096 {
            return Err("the XCF has too many image properties".to_string());
        }
        let payload = r.take(size)?;
        if prop_type == 17 && !payload.is_empty() {
            compression = payload[0] as u32;
        }
    }
    if compression > 2 {
        return Err(format!(
            "XCF tile compression {compression} is not supported"
        ));
    }

    // Layer pointers are stored topmost first. Channel and path pointers after
    // them are not needed for the flattened picture.
    let mut layer_offsets = Vec::new();
    let mut seen_offsets = HashSet::new();
    let mut layer_pointer_count = 0usize;
    loop {
        let offset = r.pointer()?;
        if offset == 0 {
            break;
        }
        layer_pointer_count += 1;
        if layer_pointer_count > 4096 {
            return Err("the XCF has too many layers".to_string());
        }
        // Ignore repeated layer pointers so one layer cannot be parsed many times.
        if seen_offsets.insert(offset) {
            layer_offsets.push(offset);
        }
    }

    let mut tile_budget = MAX_TOTAL_TILES;
    let mut layers = Vec::with_capacity(layer_offsets.len());
    for offset in layer_offsets {
        match parse_layer(data, offset, off_size, &mut tile_budget) {
            Ok(Some(layer)) => layers.push(layer),
            Ok(None) => {}
            Err(e) => return Err(e),
        }
    }
    if layers.is_empty() {
        return Err("the XCF has no visible layers".to_string());
    }

    let cw = width as usize;
    let ch = height as usize;
    let mut canvas = vec![0u8; cw * ch * 4];
    let mut tile_pixels = vec![0u8; 64 * 64 * 4];
    let mut mask_pixels = vec![0u8; 64 * 64];
    let mut plane = vec![0u8; 64 * 64];

    // Composite from the bottom layer to the top layer.
    let mut bottommost = true;
    for layer in layers.iter().rev() {
        if layer.opacity == 0 {
            continue;
        }
        let lw = layer.pixels.level_width as usize;
        let lh = layer.pixels.level_height as usize;
        let cols = lw.div_ceil(64);
        let rows = lh.div_ceil(64);
        let bpp = layer.pixels.bpp as usize;
        let opacity = layer.opacity as u32;
        let opacity_255 = opacity == 255;
        // GIMP ignores the blend mode of the bottommost visible layer.
        let mode = if bottommost {
            BlendMode::Normal
        } else {
            layer.mode
        };
        bottommost = false;
        let normal_mode = mode == BlendMode::Normal;
        for row in 0..rows {
            for col in 0..cols {
                let tile_index = row * cols + col;
                let Some(&tile_offset) = layer.pixels.tiles.get(tile_index) else {
                    continue;
                };
                // A zero tile pointer marks an empty (transparent) tile.
                if tile_offset == 0 {
                    continue;
                }
                let tile_w = (lw - col * 64).min(64);
                let tile_h = (lh - row * 64).min(64);
                // Clip the tile to the canvas before decoding it.
                let tile_x = col as i64 * 64 + layer.offset_x as i64;
                let tile_y = row as i64 * 64 + layer.offset_y as i64;
                let tx0 = if tile_x < 0 { (-tile_x) as usize } else { 0 };
                let tx1 = if tile_x + tile_w as i64 > cw as i64 {
                    (cw as i64 - tile_x).clamp(0, tile_w as i64) as usize
                } else {
                    tile_w
                };
                let ty0 = if tile_y < 0 { (-tile_y) as usize } else { 0 };
                let ty1 = if tile_y + tile_h as i64 > ch as i64 {
                    (ch as i64 - tile_y).clamp(0, tile_h as i64) as usize
                } else {
                    tile_h
                };
                if tx0 >= tx1 || ty0 >= ty1 {
                    continue;
                }
                let pixels = tile_w * tile_h;
                decode_tile(
                    data,
                    tile_offset,
                    tile_w,
                    tile_h,
                    bpp,
                    compression,
                    &mut tile_pixels[..pixels * bpp],
                    &mut plane[..pixels],
                )?;
                let has_mask = if let Some(mask) = &layer.mask {
                    let Some(&mask_offset) = mask.tiles.get(tile_index) else {
                        return Err("the XCF layer mask is incomplete".to_string());
                    };
                    if mask_offset == 0 {
                        continue;
                    }
                    decode_tile(
                        data,
                        mask_offset,
                        tile_w,
                        tile_h,
                        1,
                        compression,
                        &mut mask_pixels[..pixels],
                        &mut plane[..pixels],
                    )?;
                    true
                } else {
                    false
                };
                match bpp {
                    3 => {
                        for ty in ty0..ty1 {
                            let cy = (tile_y + ty as i64) as usize;
                            let src_row = ty * tile_w * 3;
                            let dst_row = cy * cw * 4;
                            for tx in tx0..tx1 {
                                let cx = (tile_x + tx as i64) as usize;
                                let src = src_row + tx * 3;
                                let dst = dst_row + cx * 4;
                                let (r, g, b) =
                                    (tile_pixels[src], tile_pixels[src + 1], tile_pixels[src + 2]);
                                let a = if has_mask {
                                    mask_pixels[ty * tile_w + tx] as u32
                                } else {
                                    255
                                };
                                let sa = if opacity_255 {
                                    a
                                } else {
                                    (a * opacity + 127) / 255
                                };
                                if sa == 0 {
                                    continue;
                                }
                                if normal_mode && sa == 255 {
                                    canvas[dst] = r;
                                    canvas[dst + 1] = g;
                                    canvas[dst + 2] = b;
                                    canvas[dst + 3] = 255;
                                } else {
                                    blend_over(&mut canvas[dst..dst + 4], r, g, b, sa as u8, mode);
                                }
                            }
                        }
                    }
                    4 => {
                        for ty in ty0..ty1 {
                            let cy = (tile_y + ty as i64) as usize;
                            let src_row = ty * tile_w * 4;
                            let dst_row = cy * cw * 4;
                            for tx in tx0..tx1 {
                                let cx = (tile_x + tx as i64) as usize;
                                let src = src_row + tx * 4;
                                let a = tile_pixels[src + 3] as u32;
                                if a == 0 {
                                    continue;
                                }
                                let a = if has_mask {
                                    (a * mask_pixels[ty * tile_w + tx] as u32 + 127) / 255
                                } else {
                                    a
                                };
                                if a == 0 {
                                    continue;
                                }
                                let sa = if opacity_255 {
                                    a
                                } else {
                                    (a * opacity + 127) / 255
                                };
                                if sa == 0 {
                                    continue;
                                }
                                let dst = dst_row + cx * 4;
                                let (r, g, b) =
                                    (tile_pixels[src], tile_pixels[src + 1], tile_pixels[src + 2]);
                                if normal_mode && sa == 255 {
                                    canvas[dst] = r;
                                    canvas[dst + 1] = g;
                                    canvas[dst + 2] = b;
                                    canvas[dst + 3] = 255;
                                } else {
                                    blend_over(&mut canvas[dst..dst + 4], r, g, b, sa as u8, mode);
                                }
                            }
                        }
                    }
                    1 => {
                        for ty in ty0..ty1 {
                            let cy = (tile_y + ty as i64) as usize;
                            let src_row = ty * tile_w;
                            let dst_row = cy * cw * 4;
                            for tx in tx0..tx1 {
                                let cx = (tile_x + tx as i64) as usize;
                                let v = tile_pixels[src_row + tx];
                                let dst = dst_row + cx * 4;
                                let a = if has_mask {
                                    mask_pixels[ty * tile_w + tx] as u32
                                } else {
                                    255
                                };
                                let sa = if opacity_255 {
                                    a
                                } else {
                                    (a * opacity + 127) / 255
                                };
                                if sa == 0 {
                                    continue;
                                }
                                if normal_mode && sa == 255 {
                                    canvas[dst] = v;
                                    canvas[dst + 1] = v;
                                    canvas[dst + 2] = v;
                                    canvas[dst + 3] = 255;
                                } else {
                                    blend_over(&mut canvas[dst..dst + 4], v, v, v, sa as u8, mode);
                                }
                            }
                        }
                    }
                    2 => {
                        for ty in ty0..ty1 {
                            let cy = (tile_y + ty as i64) as usize;
                            let src_row = ty * tile_w * 2;
                            let dst_row = cy * cw * 4;
                            for tx in tx0..tx1 {
                                let cx = (tile_x + tx as i64) as usize;
                                let src = src_row + tx * 2;
                                let a = tile_pixels[src + 1] as u32;
                                if a == 0 {
                                    continue;
                                }
                                let a = if has_mask {
                                    (a * mask_pixels[ty * tile_w + tx] as u32 + 127) / 255
                                } else {
                                    a
                                };
                                if a == 0 {
                                    continue;
                                }
                                let sa = if opacity_255 {
                                    a
                                } else {
                                    (a * opacity + 127) / 255
                                };
                                if sa == 0 {
                                    continue;
                                }
                                let v = tile_pixels[src];
                                let dst = dst_row + cx * 4;
                                if normal_mode && sa == 255 {
                                    canvas[dst] = v;
                                    canvas[dst + 1] = v;
                                    canvas[dst + 2] = v;
                                    canvas[dst + 3] = 255;
                                } else {
                                    blend_over(&mut canvas[dst..dst + 4], v, v, v, sa as u8, mode);
                                }
                            }
                        }
                    }
                    _ => return Err("unsupported XCF layer format".to_string()),
                }
            }
        }
    }

    // Show transparent areas on white, like a photo thumbnail viewer.
    for pixel in canvas.as_chunks_mut::<4>().0 {
        let a = pixel[3] as u32;
        if a < 255 {
            let inv = 255 - a;
            pixel[0] = ((pixel[0] as u32 * a + 255 * inv + 127) / 255) as u8;
            pixel[1] = ((pixel[1] as u32 * a + 255 * inv + 127) / 255) as u8;
            pixel[2] = ((pixel[2] as u32 * a + 255 * inv + 127) / 255) as u8;
            pixel[3] = 255;
        }
    }
    if linear {
        let lut = linear_to_srgb_table();
        for pixel in canvas.as_chunks_mut::<4>().0 {
            pixel[0] = lut[pixel[0] as usize];
            pixel[1] = lut[pixel[1] as usize];
            pixel[2] = lut[pixel[2] as usize];
        }
    }

    let image = RgbaImage::from_raw(width, height, canvas)
        .ok_or_else(|| "could not build the XCF image".to_string())?;
    Ok(DynamicImage::ImageRgba8(image))
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    off_size: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8], pos: usize, off_size: usize) -> Self {
        Self {
            data,
            pos,
            off_size,
        }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| "XCF offset overflow".to_string())?;
        if end > self.data.len() {
            return Err("the XCF file ends early".to_string());
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn pointer(&mut self) -> Result<usize, String> {
        if self.off_size == 8 {
            let b = self.take(8)?;
            let value = u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            usize::try_from(value).map_err(|_| "XCF pointer is too large".to_string())
        } else {
            Ok(self.u32()? as usize)
        }
    }
}

struct Pixels {
    bpp: u32,
    level_width: u32,
    level_height: u32,
    tiles: Vec<usize>,
}

struct Mask {
    level_width: u32,
    level_height: u32,
    tiles: Vec<usize>,
}

struct Layer {
    offset_x: i32,
    offset_y: i32,
    opacity: u8,
    mode: BlendMode,
    pixels: Pixels,
    mask: Option<Mask>,
}

/// Read a hierarchy, its first level and the tile pointers for a drawable.
fn parse_hierarchy(
    data: &[u8],
    hierarchy: usize,
    off_size: usize,
    max_width: u32,
    max_height: u32,
    tile_budget: &mut usize,
) -> Result<Option<Pixels>, String> {
    let mut hr = Reader::new(data, hierarchy, off_size);
    let hw = hr.u32()?;
    let hh = hr.u32()?;
    let bpp = hr.u32()?;
    let level_offset = hr.pointer()?;
    if hw == 0 || hh == 0 || level_offset == 0 {
        return Ok(None);
    }
    if hw > max_width || hh > max_height {
        return Err("the XCF layer dimensions are too large".to_string());
    }
    if bpp == 0 || bpp > 4 {
        return Err(format!(
            "XCF layers with {bpp} bytes per pixel are not supported"
        ));
    }
    let mut lr = Reader::new(data, level_offset, off_size);
    let level_width = lr.u32()?;
    let level_height = lr.u32()?;
    if level_width == 0 || level_height == 0 {
        return Ok(None);
    }
    if level_width > max_width || level_height > max_height {
        return Err("the XCF tile dimensions are too large".to_string());
    }
    let cols = (level_width as usize).div_ceil(64);
    let rows = (level_height as usize).div_ceil(64);
    let expected = cols
        .checked_mul(rows)
        .ok_or_else(|| "XCF tile grid is too large".to_string())?;
    if expected > MAX_TOTAL_TILES {
        return Err("the XCF layer is too large".to_string());
    }
    if expected > *tile_budget {
        return Err("the XCF has too many tiles".to_string());
    }
    *tile_budget -= expected;
    let mut tiles = Vec::with_capacity(expected);
    for _ in 0..expected {
        let tile = lr.pointer()?;
        if tile >= data.len() {
            return Err("the XCF tile list is incomplete".to_string());
        }
        tiles.push(tile);
    }
    Ok(Some(Pixels {
        bpp,
        level_width,
        level_height,
        tiles,
    }))
}

/// A layer mask is stored as a grayscale channel: width, height, name,
/// properties and a pixel hierarchy. We only need its tile data.
fn parse_mask(
    data: &[u8],
    offset: usize,
    off_size: usize,
    tile_budget: &mut usize,
) -> Result<Option<Mask>, String> {
    let mut r = Reader::new(data, offset, off_size);
    let width = r.u32()?;
    let height = r.u32()?;
    let name_len = r.u32()? as usize;
    r.take(name_len)?;
    let mut property_count = 0usize;
    loop {
        let prop_type = r.u32()?;
        let size = r.u32()? as usize;
        if prop_type == 0 {
            break;
        }
        property_count += 1;
        if property_count > 4096 {
            return Err("the XCF mask has too many properties".to_string());
        }
        r.take(size)?;
    }
    let hierarchy = r.pointer()?;
    if width == 0 || height == 0 || hierarchy == 0 {
        return Ok(None);
    }
    if width as u64 * height as u64 > MAX_IMAGE_PIXELS {
        return Err("the XCF mask is too large".to_string());
    }
    let Some(pixels) = parse_hierarchy(data, hierarchy, off_size, width, height, tile_budget)?
    else {
        return Ok(None);
    };
    // Layer masks are 8-bit grayscale. Ignore anything else for now.
    if pixels.bpp != 1 {
        return Ok(None);
    }
    Ok(Some(Mask {
        level_width: pixels.level_width,
        level_height: pixels.level_height,
        tiles: pixels.tiles,
    }))
}

fn parse_layer(
    data: &[u8],
    offset: usize,
    off_size: usize,
    tile_budget: &mut usize,
) -> Result<Option<Layer>, String> {
    let mut r = Reader::new(data, offset, off_size);
    let width = r.u32()?;
    let height = r.u32()?;
    let layer_type = r.u32()?;
    let name_len = r.u32()? as usize;
    r.take(name_len)?;
    let mut opacity = 255u8;
    let mut float_opacity: Option<u8> = None;
    let mut mode = 0u32;
    let mut visible = true;
    let mut apply_mask = true;
    let mut offset_x = 0i32;
    let mut offset_y = 0i32;
    let mut property_count = 0usize;
    loop {
        let prop_type = r.u32()?;
        let size = r.u32()? as usize;
        if prop_type == 0 {
            break;
        }
        property_count += 1;
        if property_count > 4096 {
            return Err("the XCF layer has too many properties".to_string());
        }
        let payload = r.take(size)?;
        match prop_type {
            6 if payload.len() >= 4 => {
                opacity = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]])
                    .min(255) as u8;
            }
            7 if payload.len() >= 4 => {
                mode = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
            }
            8 if payload.len() >= 4 => {
                visible = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) != 0;
            }
            11 if payload.len() >= 4 => {
                apply_mask =
                    u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) != 0;
            }
            15 if payload.len() >= 8 => {
                offset_x = i32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                offset_y = i32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
            }
            33 if payload.len() >= 4 => {
                let value = f32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                float_opacity = Some((value.clamp(0.0, 1.0) * 255.0).round() as u8);
            }
            _ => {}
        }
    }
    if let Some(value) = float_opacity {
        opacity = value;
    }
    let mode = blend_mode_from_xcf(mode);
    let hierarchy = r.pointer()?;
    let mask_offset = r.pointer()?;
    if hierarchy == 0 || !visible || opacity == 0 {
        return Ok(None);
    }
    // Layer types 0/1 are RGB/RGBA; 2/3 are gray/gray+alpha. Group layers have
    // no pixels and are skipped above because their hierarchy pointer is zero.
    if !matches!(layer_type, 0..=3) {
        return Ok(None);
    }
    if width == 0 || height == 0 {
        return Ok(None);
    }
    if width as u64 * height as u64 > MAX_IMAGE_PIXELS {
        return Err("the XCF layer is too large".to_string());
    }
    let Some(pixels) = parse_hierarchy(data, hierarchy, off_size, width, height, tile_budget)?
    else {
        return Ok(None);
    };
    let mask = if mask_offset != 0 && apply_mask {
        match parse_mask(data, mask_offset, off_size, tile_budget) {
            Ok(Some(mask))
                if mask.level_width == pixels.level_width
                    && mask.level_height == pixels.level_height =>
            {
                Some(mask)
            }
            _ => None,
        }
    } else {
        None
    };
    Ok(Some(Layer {
        offset_x,
        offset_y,
        opacity,
        mode,
        pixels,
        mask,
    }))
}

#[allow(clippy::too_many_arguments)]
fn decode_tile(
    data: &[u8],
    tile_offset: usize,
    tile_w: usize,
    tile_h: usize,
    bpp: usize,
    compression: u32,
    out: &mut [u8],
    plane: &mut [u8],
) -> Result<(), String> {
    let pixels = tile_w * tile_h;
    if out.len() != pixels * bpp {
        return Err("the XCF tile size does not match its dimensions".to_string());
    }
    match compression {
        0 => {
            let end = tile_offset
                .checked_add(pixels * bpp)
                .ok_or_else(|| "XCF tile offset overflow".to_string())?;
            if end > data.len() {
                return Err("the XCF tile ends early".to_string());
            }
            out.copy_from_slice(&data[tile_offset..end]);
        }
        1 => {
            let mut pos = tile_offset;
            for channel in 0..bpp {
                decode_rle_channel(data, &mut pos, plane)?;
                for i in 0..pixels {
                    out[i * bpp + channel] = plane[i];
                }
            }
        }
        2 => {
            let mut decoder = ZlibDecoder::new(&data[tile_offset..]);
            decoder
                .read_exact(out)
                .map_err(|e| format!("XCF zlib tile decode failed: {e}"))?;
        }
        _ => return Err("unsupported XCF compression".to_string()),
    }
    Ok(())
}

fn decode_rle_channel(data: &[u8], pos: &mut usize, out: &mut [u8]) -> Result<(), String> {
    let mut at = *pos;
    let mut written = 0usize;
    while written < out.len() {
        let op = *data
            .get(at)
            .ok_or_else(|| "the XCF RLE stream ends early".to_string())?;
        at += 1;
        let (count, fill, repeat) = if op <= 126 {
            let count = op as usize + 1;
            let value = *data
                .get(at)
                .ok_or_else(|| "the XCF RLE run is incomplete".to_string())?;
            at += 1;
            (count, Some(value), true)
        } else if op == 127 {
            let p = *data
                .get(at)
                .ok_or_else(|| "the XCF RLE run is incomplete".to_string())?
                as usize;
            let q = *data
                .get(at + 1)
                .ok_or_else(|| "the XCF RLE run is incomplete".to_string())?
                as usize;
            let value = *data
                .get(at + 2)
                .ok_or_else(|| "the XCF RLE run is incomplete".to_string())?;
            at += 3;
            (p * 256 + q, Some(value), true)
        } else if op == 128 {
            let p = *data
                .get(at)
                .ok_or_else(|| "the XCF RLE run is incomplete".to_string())?
                as usize;
            let q = *data
                .get(at + 1)
                .ok_or_else(|| "the XCF RLE run is incomplete".to_string())?
                as usize;
            at += 2;
            (p * 256 + q, None, false)
        } else {
            (256 - op as usize, None, false)
        };
        if count == 0 || written + count > out.len() {
            return Err("the XCF RLE run is too long".to_string());
        }
        if repeat {
            out[written..written + count].fill(fill.unwrap_or(0));
        } else {
            if at + count > data.len() {
                return Err("the XCF RLE literal run ends early".to_string());
            }
            out[written..written + count].copy_from_slice(&data[at..at + count]);
            at += count;
        }
        written += count;
    }
    *pos = at;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlendMode {
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    Difference,
    Addition,
    Subtract,
    Divide,
    Dodge,
    Burn,
    HardLight,
    SoftLight,
    GrainExtract,
    GrainMerge,
    Exclusion,
    LinearBurn,
}

fn blend_mode_from_xcf(mode: u32) -> BlendMode {
    match mode {
        3 | 30 => BlendMode::Multiply,
        4 | 31 => BlendMode::Screen,
        6 | 32 => BlendMode::Difference,
        7 | 33 => BlendMode::Addition,
        8 | 34 => BlendMode::Subtract,
        9 | 35 => BlendMode::Darken,
        10 | 36 => BlendMode::Lighten,
        15 | 41 => BlendMode::Divide,
        16 | 42 => BlendMode::Dodge,
        17 | 43 => BlendMode::Burn,
        18 | 44 => BlendMode::HardLight,
        5 | 19 | 45 => BlendMode::SoftLight,
        20 | 46 => BlendMode::GrainExtract,
        21 | 47 => BlendMode::GrainMerge,
        23 => BlendMode::Overlay,
        52 => BlendMode::Exclusion,
        53 => BlendMode::LinearBurn,
        // Normal (0/28), Dissolve (1) and unsupported modes blend normally.
        _ => BlendMode::Normal,
    }
}

fn linear_to_srgb_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    for (value, out) in table.iter_mut().enumerate() {
        let linear = value as f32 / 255.0;
        let srgb = if linear <= 0.003_130_8 {
            linear * 12.92
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        };
        *out = (srgb * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    table
}

fn blend_channel(mode: BlendMode, cb: f32, cs: f32) -> f32 {
    let value = match mode {
        BlendMode::Normal => cs,
        BlendMode::Multiply => cb * cs,
        BlendMode::Screen => cb + cs - cb * cs,
        BlendMode::Overlay => {
            if cb <= 0.5 {
                2.0 * cb * cs
            } else {
                1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
            }
        }
        BlendMode::Darken => cb.min(cs),
        BlendMode::Lighten => cb.max(cs),
        BlendMode::Difference => (cb - cs).abs(),
        BlendMode::Addition => (cb + cs).min(1.0),
        BlendMode::Subtract => (cb - cs).max(0.0),
        BlendMode::Divide => {
            if cs <= 0.0001 {
                if cb <= 0.0001 { 0.0 } else { 1.0 }
            } else {
                (cb / cs).min(1.0)
            }
        }
        BlendMode::Dodge => {
            if cb <= 0.0001 {
                0.0
            } else if cs >= 0.9999 {
                1.0
            } else {
                (cb / (1.0 - cs)).min(1.0)
            }
        }
        BlendMode::Burn => {
            if cb >= 0.9999 {
                1.0
            } else if cs <= 0.0001 {
                0.0
            } else {
                1.0 - ((1.0 - cb) / cs).min(1.0)
            }
        }
        BlendMode::HardLight => {
            if cs <= 0.5 {
                2.0 * cb * cs
            } else {
                1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
            }
        }
        BlendMode::SoftLight => {
            if cs <= 0.5 {
                cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
            } else {
                let d = if cb <= 0.25 {
                    ((16.0 * cb - 12.0) * cb + 4.0) * cb
                } else {
                    cb.sqrt()
                };
                cb + (2.0 * cs - 1.0) * (d - cb)
            }
        }
        BlendMode::GrainExtract => cb - cs + 0.5,
        BlendMode::GrainMerge => cb + cs - 0.5,
        BlendMode::Exclusion => cb + cs - 2.0 * cb * cs,
        BlendMode::LinearBurn => cb + cs - 1.0,
    };
    value.clamp(0.0, 1.0)
}

fn blend_over(dst: &mut [u8], sr: u8, sg: u8, sb: u8, sa: u8, mode: BlendMode) {
    if sa == 0 {
        return;
    }
    let da = dst[3];
    if mode == BlendMode::Normal {
        if da == 0 {
            dst[0] = sr;
            dst[1] = sg;
            dst[2] = sb;
            dst[3] = sa;
            return;
        }
        if sa == 255 {
            dst[0] = sr;
            dst[1] = sg;
            dst[2] = sb;
            dst[3] = 255;
            return;
        }
        let sa_f = sa as f32 / 255.0;
        let da_f = da as f32 / 255.0;
        let out_a = sa_f + da_f * (1.0 - sa_f);
        if out_a <= 0.0 {
            return;
        }
        let w_s = sa_f / out_a;
        let w_d = da_f * (1.0 - sa_f) / out_a;
        dst[0] = (sr as f32 * w_s + dst[0] as f32 * w_d)
            .round()
            .clamp(0.0, 255.0) as u8;
        dst[1] = (sg as f32 * w_s + dst[1] as f32 * w_d)
            .round()
            .clamp(0.0, 255.0) as u8;
        dst[2] = (sb as f32 * w_s + dst[2] as f32 * w_d)
            .round()
            .clamp(0.0, 255.0) as u8;
        dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        return;
    }

    let sa_f = sa as f32 / 255.0;
    let da_f = da as f32 / 255.0;
    let out_a = sa_f + da_f - sa_f * da_f;
    if out_a <= 0.0 {
        return;
    }
    let blend = |cb: u8, cs: u8| -> u8 {
        let cb_f = cb as f32 / 255.0;
        let cs_f = cs as f32 / 255.0;
        let mixed = blend_channel(mode, cb_f, cs_f);
        // Where the backdrop is transparent, keep the source colour.
        let color =
            (sa_f * ((1.0 - da_f) * cs_f + da_f * mixed) + da_f * (1.0 - sa_f) * cb_f) / out_a;
        (color * 255.0).round().clamp(0.0, 255.0) as u8
    };
    let (dr, dg, db) = (dst[0], dst[1], dst[2]);
    dst[0] = blend(dr, sr);
    dst[1] = blend(dg, sg);
    dst[2] = blend(db, sb);
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestLayer<'a> {
        name: &'a str,
        layer_type: u32,
        bpp: u32,
        pixels: &'a [u8],
        mode: u32,
        mask: Option<&'a [u8]>,
    }

    fn push_u32(buf: &mut Vec<u8>, value: u32) {
        buf.extend_from_slice(&value.to_be_bytes());
    }

    fn patch_u32(buf: &mut [u8], pos: usize, value: u32) {
        buf[pos..pos + 4].copy_from_slice(&value.to_be_bytes());
    }

    fn push_string(buf: &mut Vec<u8>, text: &str) {
        push_u32(buf, text.len() as u32 + 1);
        buf.extend_from_slice(text.as_bytes());
        buf.push(0);
    }

    /// Build a small uncompressed XCF 0 file with one 64x64 tile per drawable.
    fn build_test_xcf(width: u32, height: u32, layers: &[TestLayer<'_>]) -> Vec<u8> {
        build_test_xcf_version(width, height, layers, 0, 0)
    }

    fn build_test_xcf_version(
        width: u32,
        height: u32,
        layers: &[TestLayer<'_>],
        version: u32,
        precision: u32,
    ) -> Vec<u8> {
        build_test_xcf_full(width, height, layers, version, precision, None)
    }

    fn build_test_xcf_with_level(
        width: u32,
        height: u32,
        layers: &[TestLayer<'_>],
        level_width: u32,
        level_height: u32,
    ) -> Vec<u8> {
        build_test_xcf_full(
            width,
            height,
            layers,
            0,
            0,
            Some((level_width, level_height)),
        )
    }

    fn build_test_xcf_full(
        width: u32,
        height: u32,
        layers: &[TestLayer<'_>],
        version: u32,
        precision: u32,
        level_size: Option<(u32, u32)>,
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        if version == 0 {
            buf.extend_from_slice(b"gimp xcf file\0");
        } else {
            buf.extend_from_slice(format!("gimp xcf v{version:03}\0").as_bytes());
        }
        push_u32(&mut buf, width);
        push_u32(&mut buf, height);
        push_u32(&mut buf, 0); // RGB image
        if version >= 4 {
            push_u32(&mut buf, precision);
        }
        push_u32(&mut buf, 17); // PROP_COMPRESSION
        push_u32(&mut buf, 1);
        buf.push(0); // no compression
        push_u32(&mut buf, 0); // PROP_END
        push_u32(&mut buf, 0);
        let mut layer_ptrs = Vec::new();
        for _ in layers {
            layer_ptrs.push(buf.len());
            push_u32(&mut buf, 0);
        }
        push_u32(&mut buf, 0); // end of layer list
        push_u32(&mut buf, 0); // end of channel list

        for (index, layer) in layers.iter().enumerate() {
            let layer_offset = buf.len() as u32;
            patch_u32(&mut buf, layer_ptrs[index], layer_offset);
            push_u32(&mut buf, width);
            push_u32(&mut buf, height);
            push_u32(&mut buf, layer.layer_type);
            push_string(&mut buf, layer.name);
            push_u32(&mut buf, 6); // PROP_OPACITY
            push_u32(&mut buf, 4);
            push_u32(&mut buf, 255);
            push_u32(&mut buf, 7); // PROP_MODE
            push_u32(&mut buf, 4);
            push_u32(&mut buf, layer.mode);
            push_u32(&mut buf, 8); // PROP_VISIBLE
            push_u32(&mut buf, 4);
            push_u32(&mut buf, 1);
            push_u32(&mut buf, 0); // PROP_END
            push_u32(&mut buf, 0);
            let hptr_pos = buf.len();
            push_u32(&mut buf, 0);
            let mptr_pos = buf.len();
            push_u32(&mut buf, 0);

            let hierarchy = buf.len() as u32;
            patch_u32(&mut buf, hptr_pos, hierarchy);
            push_u32(&mut buf, width);
            push_u32(&mut buf, height);
            push_u32(&mut buf, layer.bpp);
            let level_ptr_pos = buf.len();
            push_u32(&mut buf, 0);
            let level = buf.len() as u32;
            patch_u32(&mut buf, level_ptr_pos, level);
            let (level_width, level_height) = level_size.unwrap_or((width, height));
            push_u32(&mut buf, level_width);
            push_u32(&mut buf, level_height);
            let tile_ptr_pos = buf.len();
            push_u32(&mut buf, 0);
            push_u32(&mut buf, 0); // end of tile list
            if !layer.pixels.is_empty() {
                let tile = buf.len() as u32;
                patch_u32(&mut buf, tile_ptr_pos, tile);
                buf.extend_from_slice(layer.pixels);
            }

            if let Some(mask) = layer.mask {
                let mask_offset = buf.len() as u32;
                patch_u32(&mut buf, mptr_pos, mask_offset);
                push_u32(&mut buf, width);
                push_u32(&mut buf, height);
                push_string(&mut buf, "mask");
                push_u32(&mut buf, 0); // end of channel properties
                push_u32(&mut buf, 0);
                let mh_ptr_pos = buf.len();
                push_u32(&mut buf, 0);
                let mh = buf.len() as u32;
                patch_u32(&mut buf, mh_ptr_pos, mh);
                push_u32(&mut buf, width);
                push_u32(&mut buf, height);
                push_u32(&mut buf, 1); // grayscale
                let ml_ptr_pos = buf.len();
                push_u32(&mut buf, 0);
                let ml = buf.len() as u32;
                patch_u32(&mut buf, ml_ptr_pos, ml);
                push_u32(&mut buf, width);
                push_u32(&mut buf, height);
                let mt_ptr_pos = buf.len();
                push_u32(&mut buf, 0);
                push_u32(&mut buf, 0);
                let mt = buf.len() as u32;
                patch_u32(&mut buf, mt_ptr_pos, mt);
                buf.extend_from_slice(mask);
            }
        }
        buf
    }

    #[test]
    fn composites_layer_mask_and_multiply() {
        let bottom = [200u8, 100, 50].repeat(4);
        let top = [128u8, 128, 128].repeat(4);
        let mask = [255u8, 0, 128, 255];
        let xcf = build_test_xcf(
            2,
            2,
            &[
                TestLayer {
                    name: "top",
                    layer_type: 0,
                    bpp: 3,
                    pixels: &top,
                    mode: 30, // Multiply
                    mask: Some(&mask),
                },
                TestLayer {
                    name: "bottom",
                    layer_type: 0,
                    bpp: 3,
                    pixels: &bottom,
                    mode: 0,
                    mask: None,
                },
            ],
        );
        let rgba = decode_bytes(&xcf).unwrap().to_rgba8();
        let px = |x: u32, y: u32| rgba.get_pixel(x, y).0;
        let close = |a: [u8; 4], b: [u8; 4]| {
            a.iter()
                .zip(b.iter())
                .all(|(x, y)| (*x as i32 - *y as i32).abs() <= 1)
        };
        assert!(close(px(0, 0), [100, 50, 25, 255]), "{:?}", px(0, 0));
        assert!(close(px(1, 0), [200, 100, 50, 255]), "{:?}", px(1, 0));
        assert!(close(px(0, 1), [150, 75, 37, 255]), "{:?}", px(0, 1));
        assert!(close(px(1, 1), [100, 50, 25, 255]), "{:?}", px(1, 1));
    }

    #[test]
    fn skips_empty_tile_level() {
        let bottom = [200u8, 100, 50, 255].repeat(4);
        let xcf = build_test_xcf(
            2,
            2,
            &[
                TestLayer {
                    name: "empty",
                    layer_type: 0,
                    bpp: 3,
                    pixels: &[],
                    mode: 0,
                    mask: None,
                },
                TestLayer {
                    name: "bottom",
                    layer_type: 0,
                    bpp: 3,
                    pixels: &bottom,
                    mode: 0,
                    mask: None,
                },
            ],
        );
        let rgba = decode_bytes(&xcf).unwrap().to_rgba8();
        assert_eq!(rgba.get_pixel(0, 0).0, [200, 100, 50, 255]);
    }

    #[test]
    fn composites_screen_mode_and_maps_legacy_values() {
        assert!(blend_mode_from_xcf(3) == BlendMode::Multiply);
        assert!(blend_mode_from_xcf(30) == BlendMode::Multiply);
        assert!(blend_mode_from_xcf(4) == BlendMode::Screen);
        assert!(blend_mode_from_xcf(31) == BlendMode::Screen);
        let bottom = [100u8, 150, 200].repeat(4);
        let top = [50u8, 100, 150].repeat(4);
        let xcf = build_test_xcf(
            2,
            2,
            &[
                TestLayer {
                    name: "top",
                    layer_type: 0,
                    bpp: 3,
                    pixels: &top,
                    mode: 4, // Screen (legacy)
                    mask: None,
                },
                TestLayer {
                    name: "bottom",
                    layer_type: 0,
                    bpp: 3,
                    pixels: &bottom,
                    mode: 0,
                    mask: None,
                },
            ],
        );
        let rgba = decode_bytes(&xcf).unwrap().to_rgba8();
        let p = rgba.get_pixel(0, 0);
        assert!((p[0] as i32 - 130).abs() <= 1, "{p:?}");
        assert!((p[1] as i32 - 191).abs() <= 1, "{p:?}");
        assert!((p[2] as i32 - 232).abs() <= 1, "{p:?}");
        assert_eq!(p[3], 255);
    }

    #[test]
    fn converts_linear_8bit_to_srgb() {
        let pixels = [128u8, 128, 128].repeat(4);
        let layer = TestLayer {
            name: "linear",
            layer_type: 0,
            bpp: 3,
            pixels: &pixels,
            mode: 0,
            mask: None,
        };
        let linear = build_test_xcf_version(2, 2, &[layer], 5, 100);
        let rgba = decode_bytes(&linear).unwrap().to_rgba8();
        let pixel = rgba.get_pixel(0, 0).0;
        assert!((pixel[0] as i32 - 188).abs() <= 1, "{pixel:?}");
        assert_eq!(pixel[3], 255);

        let pixels = [128u8, 128, 128].repeat(4);
        let layer = TestLayer {
            name: "gamma",
            layer_type: 0,
            bpp: 3,
            pixels: &pixels,
            mode: 0,
            mask: None,
        };
        let gamma = build_test_xcf_version(2, 2, &[layer], 5, 150);
        let rgba = decode_bytes(&gamma).unwrap().to_rgba8();
        assert_eq!(rgba.get_pixel(0, 0).0, [128, 128, 128, 255]);
    }

    #[test]
    fn rejects_too_many_layer_pointers() {
        let mut data = Vec::new();
        data.extend_from_slice(b"gimp xcf file\0");
        push_u32(&mut data, 1); // width
        push_u32(&mut data, 1); // height
        push_u32(&mut data, 0); // RGB base type
        push_u32(&mut data, 17); // compression property
        push_u32(&mut data, 1);
        data.push(0);
        push_u32(&mut data, 0); // end of properties
        push_u32(&mut data, 0);
        for _ in 0..4097 {
            push_u32(&mut data, 1);
        }
        push_u32(&mut data, 0);
        let error = match decode_bytes(&data) {
            Err(error) => error,
            Ok(_) => panic!("expected too many layer pointers to fail"),
        };
        assert!(error.contains("too many layers"), "{error}");
    }

    #[test]
    fn ignores_duplicate_layer_offsets() {
        let pixels = [255u8, 0, 0, 128].repeat(4);
        let make_layer = || TestLayer {
            name: "semi",
            layer_type: 0,
            bpp: 4,
            pixels: &pixels,
            mode: 0,
            mask: None,
        };
        let mut xcf = build_test_xcf(2, 2, &[make_layer(), make_layer()]);
        // The two layer pointers start after the 14-byte header, 12 bytes of
        // size fields, and 17 bytes of image properties.
        let first = u32::from_be_bytes(xcf[43..47].try_into().unwrap());
        xcf[47..51].copy_from_slice(&first.to_be_bytes());
        let rgba = decode_bytes(&xcf).unwrap().to_rgba8();
        let pixel = rgba.get_pixel(0, 0).0;
        assert!((pixel[0] as i32 - 255).abs() <= 1, "{pixel:?}");
        assert!((pixel[1] as i32 - 127).abs() <= 1, "{pixel:?}");
        assert!((pixel[2] as i32 - 127).abs() <= 1, "{pixel:?}");
        assert_eq!(pixel[3], 255);
    }

    #[test]
    fn rejects_oversized_tile_level_in_file() {
        let pixels = [10u8, 20, 30];
        let layer = TestLayer {
            name: "bad-level",
            layer_type: 0,
            bpp: 3,
            pixels: &pixels,
            mode: 0,
            mask: None,
        };
        let xcf = build_test_xcf_with_level(1, 1, &[layer], 64_000_000, 1);
        let error = match decode_bytes(&xcf) {
            Err(error) => error,
            Ok(_) => panic!("expected oversized tile level to fail"),
        };
        assert!(error.contains("tile dimensions"), "{error}");
    }

    #[test]
    fn rejects_oversized_tile_dimensions() {
        let mut data = Vec::new();
        push_u32(&mut data, 1); // hierarchy width
        push_u32(&mut data, 1); // hierarchy height
        push_u32(&mut data, 3); // bpp
        push_u32(&mut data, 16); // level offset
        push_u32(&mut data, 64_000_000); // level width
        push_u32(&mut data, 1); // level height
        let mut budget = MAX_TOTAL_TILES;
        let error = match parse_hierarchy(&data, 0, 4, 1, 1, &mut budget) {
            Err(error) => error,
            Ok(_) => panic!("expected oversized tile dimensions to fail"),
        };
        assert!(error.contains("tile dimensions"), "{error}");
    }

    #[test]
    fn rejects_tile_budget_overrun() {
        let mut data = Vec::new();
        push_u32(&mut data, 1); // hierarchy width
        push_u32(&mut data, 1); // hierarchy height
        push_u32(&mut data, 3); // bpp
        push_u32(&mut data, 16); // level offset
        push_u32(&mut data, 1); // level width
        push_u32(&mut data, 1); // level height
        push_u32(&mut data, 20); // tile pointer
        let mut budget = 0;
        let error = match parse_hierarchy(&data, 0, 4, 1, 1, &mut budget) {
            Err(error) => error,
            Ok(_) => panic!("expected tile budget overrun to fail"),
        };
        assert!(error.contains("too many tiles"), "{error}");
    }

    #[test]
    fn rle_channel_decodes_runs_and_literals() {
        let data = [
            2, 9, // three copies of 9
            253, 10, 20, 30, // three literal bytes
            127, 0, 3, 7, // three copies of 7
            128, 0, 2, 4, 5, // two literal bytes
        ];
        let mut out = [0u8; 11];
        let mut pos = 0;
        decode_rle_channel(&data, &mut pos, &mut out).unwrap();
        assert_eq!(out, [9, 9, 9, 10, 20, 30, 7, 7, 7, 4, 5]);
        assert_eq!(pos, data.len());
    }

    #[test]
    #[ignore = "reads XCF files from BUNNERY_TEST_PICTURES"]
    fn live_decodes_xcf_files() {
        let Some(root) = crate::util::test_pictures_dir() else {
            eprintln!("BUNNERY_TEST_PICTURES is not set; skipping");
            return;
        };
        let mut checked = 0;
        for entry in walkdir::WalkDir::new(root).into_iter().flatten() {
            let path = entry.path();
            if !entry.file_type().is_file() || !crate::util::is_xcf_path(path) {
                continue;
            }
            let dims = image_dimensions(path).expect("XCF dimensions");
            let image = decode_image(path).expect("XCF decode");
            assert_eq!((image.width(), image.height()), dims, "{}", path.display());
            let rgba = image.to_rgba8();
            let first = rgba.get_pixel(0, 0);
            assert!(
                rgba.pixels().any(|p| p != first),
                "decoded XCF should not be blank: {}",
                path.display()
            );
            checked += 1;
        }
        assert!(checked > 0, "no XCF files found in BUNNERY_TEST_PICTURES");
    }
}

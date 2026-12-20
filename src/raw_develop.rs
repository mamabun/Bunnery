//! Non-destructive develop adjustments for camera RAW files.
//!
//! The Windows RAW codec gives us an 8-bit RGB image. These adjustments work
//! on that decoded image, like a quick develop panel: white balance, tone,
//! hue, saturation and vibrance. The original file is never changed.

use std::path::{Path, PathBuf};

use egui::{Color32, ColorImage};
use image::{ExtendedColorType, ImageEncoder};

/// Slider values for one RAW photo. All values are relative to the decoded
/// image, so zero means "no change".
#[derive(Clone, Debug, PartialEq)]
pub struct RawAdjustments {
    /// -100 (cool/blue) .. 100 (warm/yellow).
    pub temperature: f32,
    /// -100 (green) .. 100 (magenta).
    pub tint: f32,
    /// Exposure in stops, -2.0 .. 2.0.
    pub exposure: f32,
    /// -100 .. 100.
    pub contrast: f32,
    /// -100 .. 100.
    pub highlights: f32,
    /// -100 .. 100.
    pub shadows: f32,
    /// -100 .. 100.
    pub whites: f32,
    /// -100 .. 100.
    pub blacks: f32,
    /// -100 .. 100.
    pub saturation: f32,
    /// -100 .. 100.
    pub vibrance: f32,
    /// Hue rotation in degrees, -180 .. 180.
    pub hue: f32,
}

impl Default for RawAdjustments {
    fn default() -> Self {
        Self {
            temperature: 0.0,
            tint: 0.0,
            exposure: 0.0,
            contrast: 0.0,
            highlights: 0.0,
            shadows: 0.0,
            whites: 0.0,
            blacks: 0.0,
            saturation: 0.0,
            vibrance: 0.0,
            hue: 0.0,
        }
    }
}

impl RawAdjustments {
    pub fn is_default(&self) -> bool {
        self.temperature.abs() < 0.001
            && self.tint.abs() < 0.001
            && self.exposure.abs() < 0.001
            && self.contrast.abs() < 0.001
            && self.highlights.abs() < 0.001
            && self.shadows.abs() < 0.001
            && self.whites.abs() < 0.001
            && self.blacks.abs() < 0.001
            && self.saturation.abs() < 0.001
            && self.vibrance.abs() < 0.001
            && self.hue.abs() < 0.001
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// File format for an exported develop copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Jpeg,
    Png,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Jpeg => "jpg",
            ExportFormat::Png => "png",
        }
    }
}

/// Pick a new file next to the original, for example `photo_edited.jpg`.
/// Existing files are never overwritten.
#[cfg(test)]
fn next_export_path(original: &Path, format: ExportFormat) -> PathBuf {
    let mut number = 1u32;
    loop {
        let candidate = export_candidate(original, format, number);
        if number >= 10_000 || !candidate.exists() {
            return candidate;
        }
        number += 1;
    }
}

fn export_candidate(original: &Path, format: ExportFormat, number: u32) -> PathBuf {
    let parent = original
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stem = original
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "photo".to_string());
    let extension = format.extension();
    if number <= 1 {
        parent.join(format!("{stem}_edited.{extension}"))
    } else {
        parent.join(format!("{stem}_edited-{number}.{extension}"))
    }
}

/// Apply the develop adjustments and save a JPEG or PNG copy next to the
/// original RAW file. Returns the path of the new file.
pub fn save_copy(
    base: &ColorImage,
    adj: &RawAdjustments,
    original: &Path,
    format: ExportFormat,
) -> Result<PathBuf, String> {
    let adjusted = apply(base, adj);
    save_image_copy(&adjusted, original, format)
}

/// Save a decoded image as a JPEG or PNG copy next to the original file.
/// Existing files are never overwritten. Returns the path of the new file.
pub fn save_image_copy(
    image: &ColorImage,
    original: &Path,
    format: ExportFormat,
) -> Result<PathBuf, String> {
    let [width, height] = image.resolution();
    let width_u32 = u32::try_from(width).map_err(|_| "the image is too wide".to_string())?;
    let height_u32 = u32::try_from(height).map_err(|_| "the image is too tall".to_string())?;
    let has_alpha = image.pixels().iter().any(|pixel| pixel.a() < 255);
    let mut rgb = Vec::with_capacity(width * height * 3);
    let mut rgba = Vec::new();
    if has_alpha {
        rgba.reserve(width * height * 4);
    }
    for pixel in image.pixels() {
        let [r, g, b, a] = pixel.to_srgba_unmultiplied();
        if has_alpha {
            rgba.extend_from_slice(&[r, g, b, a]);
            // JPEG has no alpha channel. Flatten transparent pixels onto white.
            let alpha = a as f32 / 255.0;
            let inv = 1.0 - alpha;
            rgb.extend_from_slice(&[
                (r as f32 * alpha + 255.0 * inv).round() as u8,
                (g as f32 * alpha + 255.0 * inv).round() as u8,
                (b as f32 * alpha + 255.0 * inv).round() as u8,
            ]);
        } else {
            rgb.extend_from_slice(&[r, g, b]);
        }
    }
    let rgb_image = image::RgbImage::from_raw(width_u32, height_u32, rgb)
        .ok_or_else(|| "the image pixels do not fit the image size".to_string())?;
    let mut created = None;
    for number in 1..10_000u32 {
        let candidate = export_candidate(original, format, number);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                created = Some((candidate, file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("could not create the file: {e}")),
        }
    }
    let Some((path, mut file)) = created else {
        return Err("could not find a free export file name".to_string());
    };
    let result = (|| -> Result<(), String> {
        match format {
            ExportFormat::Jpeg => {
                let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, 92);
                encoder
                    .encode_image(&rgb_image)
                    .map_err(|e| format!("could not encode the JPEG: {e}"))?;
            }
            ExportFormat::Png => {
                let encoder = image::codecs::png::PngEncoder::new(&mut file);
                if has_alpha {
                    encoder
                        .write_image(&rgba, width_u32, height_u32, ExtendedColorType::Rgba8)
                        .map_err(|e| format!("could not encode the PNG: {e}"))?;
                } else {
                    encoder
                        .write_image(
                            rgb_image.as_raw(),
                            width_u32,
                            height_u32,
                            ExtendedColorType::Rgb8,
                        )
                        .map_err(|e| format!("could not encode the PNG: {e}"))?;
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }
    Ok(path)
}

const LUT_SIZE: usize = 1024;

/// Apply the adjustments to a decoded image and return a new image.
pub fn apply(base: &ColorImage, adj: &RawAdjustments) -> ColorImage {
    if adj.is_default() {
        return base.clone();
    }

    let [width, height] = base.resolution();
    let lut = build_tone_lut(adj);

    let temp = adj.temperature.clamp(-100.0, 100.0) / 100.0;
    let tint = adj.tint.clamp(-100.0, 100.0) / 100.0;
    let r_gain = 1.0 + 0.22 * temp + 0.06 * tint;
    let g_gain = 1.0 - 0.12 * tint;
    let b_gain = 1.0 - 0.22 * temp + 0.06 * tint;

    let hue = adj.hue.clamp(-180.0, 180.0);
    let hue_active = hue.abs() > 0.001;
    let m = hue_matrix(hue);

    let saturation = 1.0 + adj.saturation.clamp(-100.0, 100.0) / 100.0;
    let vibrance = adj.vibrance.clamp(-100.0, 100.0) / 100.0;
    let color_active = (saturation - 1.0).abs() > 0.001 || vibrance.abs() > 0.001;

    let mut pixels = Vec::with_capacity(base.pixels().len());
    for pixel in base.pixels() {
        let [r8, g8, b8, a] = pixel.to_srgba_unmultiplied();
        let mut r = r8 as f32 * (1.0 / 255.0);
        let mut g = g8 as f32 * (1.0 / 255.0);
        let mut b = b8 as f32 * (1.0 / 255.0);

        // White balance.
        r = (r * r_gain).clamp(0.0, 1.0);
        g = (g * g_gain).clamp(0.0, 1.0);
        b = (b * b_gain).clamp(0.0, 1.0);

        // Tone curve: exposure, highlights, shadows, whites, blacks, contrast.
        r = lut_value(&lut, r);
        g = lut_value(&lut, g);
        b = lut_value(&lut, b);

        // Hue rotation around the gray axis.
        if hue_active {
            let nr = m[0] * r + m[1] * g + m[2] * b;
            let ng = m[3] * r + m[4] * g + m[5] * b;
            let nb = m[6] * r + m[7] * g + m[8] * b;
            r = nr;
            g = ng;
            b = nb;
        }

        // Saturation and vibrance around luma.
        if color_active {
            let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            let current_sat = if max > 0.00001 {
                (max - min) / max
            } else {
                0.0
            };
            let factor = saturation * (1.0 + vibrance * (1.0 - current_sat) * 0.8);
            r = luma + (r - luma) * factor;
            g = luma + (g - luma) * factor;
            b = luma + (b - luma) * factor;
        }

        let r = (r.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        let g = (g.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        let b = (b.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        pixels.push(if a == 255 {
            Color32::from_rgb(r, g, b)
        } else {
            Color32::from_rgba_unmultiplied(r, g, b, a)
        });
    }

    ColorImage::new([width, height], pixels)
}

fn lut_value(lut: &[f32], value: f32) -> f32 {
    let index = (value.clamp(0.0, 1.0) * (LUT_SIZE - 1) as f32 + 0.5) as usize;
    lut[index.min(LUT_SIZE - 1)]
}

fn build_tone_lut(adj: &RawAdjustments) -> Vec<f32> {
    let mut lut = vec![0.0f32; LUT_SIZE];
    let exposure_gain = 2.0f32.powf(adj.exposure.clamp(-2.0, 2.0));
    let contrast = adj.contrast.clamp(-100.0, 100.0) / 100.0;
    let highlights = adj.highlights.clamp(-100.0, 100.0) / 100.0;
    let shadows = adj.shadows.clamp(-100.0, 100.0) / 100.0;
    let whites = adj.whites.clamp(-100.0, 100.0) / 100.0;
    let blacks = adj.blacks.clamp(-100.0, 100.0) / 100.0;

    for (i, slot) in lut.iter_mut().enumerate() {
        let x = i as f32 / (LUT_SIZE - 1) as f32;
        let linear = srgb_to_linear(x) * exposure_gain;
        let mut v = linear_to_srgb(linear.max(0.0)).clamp(0.0, 1.0);

        // Highlights: recover or brighten the bright end.
        let mask = smoothstep(0.45, 1.0, v);
        if highlights >= 0.0 {
            v += highlights * mask * (1.0 - v) * 0.8;
        } else {
            v += highlights * mask * v * 0.5;
        }

        // Shadows: lift or deepen the dark end.
        let mask = 1.0 - smoothstep(0.0, 0.55, v);
        if shadows >= 0.0 {
            v += shadows * mask * (1.0 - v) * 0.5;
        } else {
            v += shadows * mask * v * 0.5;
        }

        // Whites: move the white point.
        let mask = smoothstep(0.55, 1.0, v);
        if whites >= 0.0 {
            v += whites * mask * (1.0 - v) * 0.8;
        } else {
            v += whites * mask * v * 0.4;
        }

        // Blacks: move the black point.
        let mask = 1.0 - smoothstep(0.0, 0.45, v);
        if blacks >= 0.0 {
            v += blacks * mask * (1.0 - v) * 0.3;
        } else {
            v += blacks * mask * v * 0.5;
        }

        // Contrast around middle gray.
        v = (v - 0.5) * (1.0 + contrast * 0.8) + 0.5;
        *slot = v.clamp(0.0, 1.0);
    }
    lut
}

fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(value: f32) -> f32 {
    if value <= 0.0031308 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Rotation matrix around the gray axis (1, 1, 1).
fn hue_matrix(degrees: f32) -> [f32; 9] {
    let angle = degrees.to_radians();
    let (sin, cos) = angle.sin_cos();
    let omc = 1.0 - cos;
    let third: f32 = 1.0 / 3.0;
    let sqrt_third = third.sqrt();
    [
        cos + omc * third,
        omc * third - sqrt_third * sin,
        omc * third + sqrt_third * sin,
        omc * third + sqrt_third * sin,
        cos + omc * third,
        omc * third - sqrt_third * sin,
        omc * third - sqrt_third * sin,
        omc * third + sqrt_third * sin,
        cos + omc * third,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(pixels: &[[u8; 3]]) -> ColorImage {
        ColorImage::new(
            [pixels.len(), 1],
            pixels
                .iter()
                .map(|p| Color32::from_rgb(p[0], p[1], p[2]))
                .collect(),
        )
    }

    #[test]
    fn default_keeps_pixels() {
        let base = image(&[[10, 20, 30], [200, 100, 50]]);
        let result = apply(&base, &RawAdjustments::default());
        assert_eq!(result.pixels(), base.pixels());
    }

    #[test]
    fn temperature_warms_and_cools() {
        let base = image(&[[128, 128, 128]]);
        let warm = apply(
            &base,
            &RawAdjustments {
                temperature: 100.0,
                ..Default::default()
            },
        );
        let cool = apply(
            &base,
            &RawAdjustments {
                temperature: -100.0,
                ..Default::default()
            },
        );
        let warm = warm.pixels()[0];
        let cool = cool.pixels()[0];
        assert!(warm.r() > warm.b());
        assert!(cool.b() > cool.r());
    }

    #[test]
    fn exposure_brightens_and_darkens() {
        let base = image(&[[100, 100, 100]]);
        let bright = apply(
            &base,
            &RawAdjustments {
                exposure: 1.0,
                ..Default::default()
            },
        );
        let dark = apply(
            &base,
            &RawAdjustments {
                exposure: -1.0,
                ..Default::default()
            },
        );
        assert!(bright.pixels()[0].r() > 100);
        assert!(dark.pixels()[0].r() < 100);
    }

    #[test]
    fn saturation_minus_hundred_is_gray() {
        let base = image(&[[200, 50, 50]]);
        let result = apply(
            &base,
            &RawAdjustments {
                saturation: -100.0,
                ..Default::default()
            },
        );
        let p = result.pixels()[0];
        assert!((p.r() as i32 - p.g() as i32).abs() <= 1);
        assert!((p.g() as i32 - p.b() as i32).abs() <= 1);
    }

    #[test]
    fn hue_rotates_red_toward_green() {
        let base = image(&[[200, 40, 40]]);
        let result = apply(
            &base,
            &RawAdjustments {
                hue: 120.0,
                ..Default::default()
            },
        );
        let p = result.pixels()[0];
        assert!(p.g() > p.r());
    }

    #[test]
    fn reset_restores_default() {
        let mut adj = RawAdjustments {
            exposure: 1.0,
            saturation: 25.0,
            ..Default::default()
        };
        assert!(!adj.is_default());
        adj.reset();
        assert!(adj.is_default());
    }

    #[test]
    fn export_path_does_not_overwrite() {
        let dir = std::env::temp_dir().join(format!("bunnery-export-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let original = dir.join("photo.CR2");
        let first = next_export_path(&original, ExportFormat::Jpeg);
        assert_eq!(first, dir.join("photo_edited.jpg"));
        std::fs::write(&first, b"existing").unwrap();
        let second = next_export_path(&original, ExportFormat::Jpeg);
        assert_eq!(second, dir.join("photo_edited-2.jpg"));
        let png = next_export_path(&original, ExportFormat::Png);
        assert_eq!(png, dir.join("photo_edited.png"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_copy_writes_jpeg_and_png() {
        let dir = std::env::temp_dir().join(format!("bunnery-export-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let original = dir.join("photo.CR2");
        let base = image(&[[200, 50, 50], [40, 120, 220]]);
        let adj = RawAdjustments {
            saturation: -100.0,
            ..Default::default()
        };
        let jpeg = save_copy(&base, &adj, &original, ExportFormat::Jpeg).unwrap();
        assert_eq!(jpeg, dir.join("photo_edited.jpg"));
        let decoded = image::open(&jpeg).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2, 1));
        let png = save_copy(&base, &adj, &original, ExportFormat::Png).unwrap();
        assert_eq!(png, dir.join("photo_edited.png"));
        let decoded = image::open(&png).unwrap().to_rgb8();
        assert_eq!((decoded.width(), decoded.height()), (2, 1));
        let pixel = decoded.get_pixel(0, 0);
        assert!((pixel[0] as i32 - pixel[1] as i32).abs() <= 1);
        assert!((pixel[1] as i32 - pixel[2] as i32).abs() <= 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn png_export_keeps_straight_alpha() {
        let dir = std::env::temp_dir().join(format!("bunnery-export-alpha-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let original = dir.join("photo.png");
        let image = ColorImage::new(
            [2, 1],
            vec![
                Color32::from_rgba_unmultiplied(255, 0, 0, 128),
                Color32::from_rgba_unmultiplied(0, 255, 0, 128),
            ],
        );
        let png = save_image_copy(&image, &original, ExportFormat::Png).unwrap();
        let decoded = image::open(&png).unwrap().to_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 128]);
        assert_eq!(decoded.get_pixel(1, 0).0, [0, 255, 0, 128]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Basic non-destructive drawing edits for photos.
//!
//! The original file is never changed. Strokes are painted into an edited
//! copy of the decoded image, and the user can save that copy as JPEG or PNG.

use std::collections::HashMap;

use egui::{Color32, ColorImage, TextureId, TextureOptions};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditTool {
    Pen,
    Highlighter,
    Marker,
    Eraser,
}

impl EditTool {
    pub const ALL: [EditTool; 4] = [
        EditTool::Pen,
        EditTool::Highlighter,
        EditTool::Marker,
        EditTool::Eraser,
    ];

    pub fn label(self) -> &'static str {
        match self {
            EditTool::Pen => "Pen",
            EditTool::Highlighter => "Highlighter",
            EditTool::Marker => "Marker",
            EditTool::Eraser => "Eraser",
        }
    }

    /// Brush width in image pixels.
    pub fn width(self) -> f32 {
        match self {
            EditTool::Pen => 4.0,
            EditTool::Highlighter => 26.0,
            EditTool::Marker => 12.0,
            EditTool::Eraser => 24.0,
        }
    }

    pub fn opacity(self) -> f32 {
        match self {
            EditTool::Highlighter => 0.35,
            _ => 1.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct EditStroke {
    pub tool: EditTool,
    pub color: [u8; 3],
    pub width: f32,
    pub points: Vec<[f32; 2]>,
}

pub struct EditState {
    pub tool: EditTool,
    pub color: [u8; 3],
    /// Hue 0..360, saturation 0..1, value 0..1.
    pub hsv: [f32; 3],
    pub hex_input: String,
    /// True while the eyedropper waits for a click on the image.
    pub picking: bool,
    pub strokes: Vec<EditStroke>,
    pub current: Option<EditStroke>,
    /// Pixels before the active stroke, and the highest coverage each pixel
    /// has received from that stroke.
    current_under: HashMap<usize, Color32>,
    current_coverage: HashMap<usize, f32>,
    pub base: ColorImage,
    pub edited: ColorImage,
    wheel_texture: Option<egui::TextureHandle>,
    wheel_value: u8,
    wheel_size: usize,
}

impl EditState {
    pub fn new(base: ColorImage) -> Self {
        let edited = base.clone();
        let color = [255, 64, 64];
        Self {
            tool: EditTool::Pen,
            color,
            hsv: rgb_to_hsv(color),
            hex_input: format_hex(color),
            picking: false,
            strokes: Vec::new(),
            current: None,
            current_under: HashMap::new(),
            current_coverage: HashMap::new(),
            base,
            edited,
            wheel_texture: None,
            wheel_value: 255,
            wheel_size: 0,
        }
    }

    pub fn set_color_rgb(&mut self, rgb: [u8; 3]) {
        self.color = rgb;
        self.hsv = rgb_to_hsv(rgb);
        self.hex_input = format_hex(rgb);
    }

    pub fn set_hsv(&mut self, hue: f32, saturation: f32, value: f32) {
        self.hsv = [
            hue.rem_euclid(360.0),
            saturation.clamp(0.0, 1.0),
            value.clamp(0.0, 1.0),
        ];
        self.color = hsv_to_rgb(self.hsv[0], self.hsv[1], self.hsv[2]);
        self.hex_input = format_hex(self.color);
    }

    pub fn apply_hex(&mut self) {
        if let Some(rgb) = parse_hex(&self.hex_input) {
            self.set_color_rgb(rgb);
        }
    }

    pub fn has_edits(&self) -> bool {
        !self.strokes.is_empty() || self.current.is_some()
    }

    pub fn begin_stroke(&mut self, point: [f32; 2]) -> Option<[usize; 4]> {
        if self.picking {
            return None;
        }
        if let Some(previous) = self.current.take()
            && !previous.points.is_empty()
        {
            self.strokes.push(previous);
        }
        self.current_under.clear();
        self.current_coverage.clear();
        let stroke = EditStroke {
            tool: self.tool,
            color: self.color,
            width: self.tool.width(),
            points: vec![point],
        };
        let dirty = rasterize_segment_live(
            &mut self.edited,
            &self.base,
            &stroke,
            &mut self.current_under,
            &mut self.current_coverage,
            point,
            point,
        );
        self.current = Some(stroke);
        dirty
    }

    pub fn extend_stroke(&mut self, point: [f32; 2]) -> Option<[usize; 4]> {
        let (tool, color, width, last) = {
            let stroke = self.current.as_ref()?;
            let last = *stroke.points.last()?;
            (stroke.tool, stroke.color, stroke.width, last)
        };
        if (point[0] - last[0]).abs() < 0.01 && (point[1] - last[1]).abs() < 0.01 {
            return None;
        }
        if let Some(stroke) = self.current.as_mut() {
            stroke.points.push(point);
        }
        let segment = EditStroke {
            tool,
            color,
            width,
            points: vec![last, point],
        };
        rasterize_segment_live(
            &mut self.edited,
            &self.base,
            &segment,
            &mut self.current_under,
            &mut self.current_coverage,
            last,
            point,
        )
    }

    pub fn end_stroke(&mut self) {
        if let Some(stroke) = self.current.take()
            && !stroke.points.is_empty()
        {
            self.strokes.push(stroke);
        }
        self.current_under.clear();
        self.current_coverage.clear();
    }

    pub fn undo(&mut self) -> bool {
        self.current = None;
        self.current_under.clear();
        self.current_coverage.clear();
        if self.strokes.pop().is_some() {
            self.rebuild();
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) -> bool {
        if self.strokes.is_empty() && self.current.is_none() {
            return false;
        }
        self.strokes.clear();
        self.current = None;
        self.current_under.clear();
        self.current_coverage.clear();
        self.edited = self.base.clone();
        true
    }

    /// Restore saved strokes and rebuild the edited image.
    pub fn restore_strokes(&mut self, strokes: Vec<EditStroke>) {
        self.strokes = strokes;
        self.current = None;
        self.current_under.clear();
        self.current_coverage.clear();
        self.rebuild();
    }

    fn rebuild(&mut self) {
        self.edited = self.base.clone();
        let strokes = self.strokes.clone();
        for stroke in &strokes {
            rasterize_stroke_once(&mut self.edited, &self.base, stroke);
        }
    }

    pub fn pick_color(&self, point: [f32; 2]) -> Option<[u8; 3]> {
        let [width, height] = self.edited.resolution();
        if width == 0 || height == 0 {
            return None;
        }
        let x = (point[0].floor() as isize).clamp(0, width as isize - 1) as usize;
        let y = (point[1].floor() as isize).clamp(0, height as isize - 1) as usize;
        let pixel = self.edited.pixels()[y * width + x];
        let [r, g, b, _] = pixel.to_srgba_unmultiplied();
        Some([r, g, b])
    }

    /// Build (or reuse) the hue/saturation wheel texture for the current value.
    pub fn color_wheel_texture(&mut self, ctx: &egui::Context, size: usize) -> TextureId {
        let value = (self.hsv[2] * 255.0).round() as u8;
        if self.wheel_texture.is_none() || self.wheel_value != value || self.wheel_size != size {
            let image = make_wheel(size, value);
            if let Some(texture) = &mut self.wheel_texture {
                texture.set(image, TextureOptions::LINEAR);
            } else {
                self.wheel_texture =
                    Some(ctx.load_texture("edit-color-wheel", image, TextureOptions::LINEAR));
            }
            self.wheel_value = value;
            self.wheel_size = size;
        }
        self.wheel_texture
            .as_ref()
            .map(|texture| texture.id())
            .unwrap_or(TextureId::Managed(0))
    }
}

/// Rasterize a whole stroke once. Each pixel uses the highest coverage the
/// stroke reaches, so overlapping segments do not stack opacity.
fn rasterize_stroke_once(
    edited: &mut ColorImage,
    base: &ColorImage,
    stroke: &EditStroke,
) -> Option<[usize; 4]> {
    if stroke.points.is_empty() {
        return None;
    }
    let [width, height] = edited.resolution();
    if width == 0 || height == 0 {
        return None;
    }
    let mut coverage: HashMap<usize, f32> = HashMap::new();
    let mut dirty: Option<[usize; 4]> = None;
    let mut add_segment = |p0: [f32; 2], p1: [f32; 2]| {
        if let Some(rect) =
            accumulate_segment_coverage(&mut coverage, width, height, stroke, p0, p1)
        {
            dirty = Some(match dirty {
                Some(old) => [
                    old[0].min(rect[0]),
                    old[1].min(rect[1]),
                    old[2].max(rect[2]),
                    old[3].max(rect[3]),
                ],
                None => rect,
            });
        }
    };
    if stroke.points.len() == 1 {
        add_segment(stroke.points[0], stroke.points[0]);
    } else {
        for pair in stroke.points.windows(2) {
            add_segment(pair[0], pair[1]);
        }
    }
    let base_pixels = base.pixels();
    let pixels = edited.pixels_mut();
    for (index, cov) in coverage {
        let under = pixels[index];
        pixels[index] = composite_pixel(base_pixels[index], under, stroke, cov);
    }
    dirty
}

/// Rasterize one segment of the active stroke. The first value seen for a
/// pixel is kept as the pixel before the stroke, and the highest coverage is
/// composited over it.
fn rasterize_segment_live(
    edited: &mut ColorImage,
    base: &ColorImage,
    stroke: &EditStroke,
    under: &mut HashMap<usize, Color32>,
    coverage: &mut HashMap<usize, f32>,
    p0: [f32; 2],
    p1: [f32; 2],
) -> Option<[usize; 4]> {
    let [width, height] = edited.resolution();
    let (min_x, min_y, max_x, max_y) = segment_bounds(width, height, stroke, p0, p1)?;
    let mut dirty: Option<[usize; 4]> = None;
    for y in min_y..max_y {
        for x in min_x..max_x {
            let cov = segment_coverage_at(x, y, stroke, p0, p1);
            if cov <= 0.0 {
                continue;
            }
            let index = y * width + x;
            let old = coverage.get(&index).copied().unwrap_or(0.0);
            if cov <= old {
                continue;
            }
            let under_pixel = *under.entry(index).or_insert_with(|| edited.pixels()[index]);
            coverage.insert(index, cov);
            let base_pixel = base.pixels()[index];
            edited.pixels_mut()[index] = composite_pixel(base_pixel, under_pixel, stroke, cov);
            dirty = Some(match dirty {
                Some(old) => [
                    old[0].min(x),
                    old[1].min(y),
                    old[2].max(x + 1),
                    old[3].max(y + 1),
                ],
                None => [x, y, x + 1, y + 1],
            });
        }
    }
    dirty
}

fn accumulate_segment_coverage(
    coverage: &mut HashMap<usize, f32>,
    width: usize,
    height: usize,
    stroke: &EditStroke,
    p0: [f32; 2],
    p1: [f32; 2],
) -> Option<[usize; 4]> {
    let (min_x, min_y, max_x, max_y) = segment_bounds(width, height, stroke, p0, p1)?;
    let mut dirty: Option<[usize; 4]> = None;
    for y in min_y..max_y {
        for x in min_x..max_x {
            let cov = segment_coverage_at(x, y, stroke, p0, p1);
            if cov <= 0.0 {
                continue;
            }
            let index = y * width + x;
            let old = coverage.get(&index).copied().unwrap_or(0.0);
            if cov > old {
                coverage.insert(index, cov);
            }
            dirty = Some(match dirty {
                Some(old) => [
                    old[0].min(x),
                    old[1].min(y),
                    old[2].max(x + 1),
                    old[3].max(y + 1),
                ],
                None => [x, y, x + 1, y + 1],
            });
        }
    }
    dirty
}

fn segment_bounds(
    width: usize,
    height: usize,
    stroke: &EditStroke,
    p0: [f32; 2],
    p1: [f32; 2],
) -> Option<(usize, usize, usize, usize)> {
    if width == 0 || height == 0 {
        return None;
    }
    let radius = (stroke.width * 0.5).max(0.5);
    let min_x = ((p0[0].min(p1[0]) - radius - 1.0).floor() as isize).max(0) as usize;
    let min_y = ((p0[1].min(p1[1]) - radius - 1.0).floor() as isize).max(0) as usize;
    let max_x = ((p0[0].max(p1[0]) + radius + 1.0).ceil() as isize).min(width as isize) as usize;
    let max_y = ((p0[1].max(p1[1]) + radius + 1.0).ceil() as isize).min(height as isize) as usize;
    (min_x < max_x && min_y < max_y).then_some((min_x, min_y, max_x, max_y))
}

fn segment_coverage_at(x: usize, y: usize, stroke: &EditStroke, p0: [f32; 2], p1: [f32; 2]) -> f32 {
    let radius = (stroke.width * 0.5).max(0.5);
    let px = x as f32 + 0.5;
    let py = y as f32 + 0.5;
    let distance = distance_to_segment(px, py, p0[0], p0[1], p1[0], p1[1]);
    (radius - distance + 0.5).clamp(0.0, 1.0)
}

fn composite_pixel(base: Color32, under: Color32, stroke: &EditStroke, coverage: f32) -> Color32 {
    let coverage = coverage.clamp(0.0, 1.0);
    if coverage <= 0.0 {
        return under;
    }
    let [br, bg, bb, ba] = base.to_srgba_unmultiplied();
    let [dr, dg, db, da] = under.to_srgba_unmultiplied();
    if stroke.tool == EditTool::Eraser {
        let r = dr as f32 * (1.0 - coverage) + br as f32 * coverage;
        let g = dg as f32 * (1.0 - coverage) + bg as f32 * coverage;
        let b = db as f32 * (1.0 - coverage) + bb as f32 * coverage;
        let a = da as f32 * (1.0 - coverage) + ba as f32 * coverage;
        return Color32::from_rgba_unmultiplied(
            r.round().clamp(0.0, 255.0) as u8,
            g.round().clamp(0.0, 255.0) as u8,
            b.round().clamp(0.0, 255.0) as u8,
            a.round().clamp(0.0, 255.0) as u8,
        );
    }
    let src = stroke.color;
    let sa = stroke.tool.opacity() * coverage;
    let da_f = da as f32 / 255.0;
    let out_a = sa + da_f * (1.0 - sa);
    if out_a <= 0.0 {
        return Color32::TRANSPARENT;
    }
    let r = (src[0] as f32 * sa + dr as f32 * da_f * (1.0 - sa)) / out_a;
    let g = (src[1] as f32 * sa + dg as f32 * da_f * (1.0 - sa)) / out_a;
    let b = (src[2] as f32 * sa + db as f32 * da_f * (1.0 - sa)) / out_a;
    Color32::from_rgba_unmultiplied(
        r.round().clamp(0.0, 255.0) as u8,
        g.round().clamp(0.0, 255.0) as u8,
        b.round().clamp(0.0, 255.0) as u8,
        (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

fn distance_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let dx = bx - ax;
    let dy = by - ay;
    let length_squared = dx * dx + dy * dy;
    let t = if length_squared > 0.0 {
        (((px - ax) * dx + (py - ay) * dy) / length_squared).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let cx = ax + t * dx;
    let cy = ay + t * dy;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

fn make_wheel(size: usize, value: u8) -> ColorImage {
    let size = size.max(8);
    let center = size as f32 * 0.5;
    let radius = center - 1.0;
    let value = value as f32 / 255.0;
    let mut pixels = Vec::with_capacity(size * size);
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 + 0.5 - center;
            let dy = y as f32 + 0.5 - center;
            let distance = (dx * dx + dy * dy).sqrt();
            if distance > radius {
                pixels.push(Color32::TRANSPARENT);
                continue;
            }
            let hue = dy.atan2(dx).to_degrees().rem_euclid(360.0);
            let saturation = (distance / radius).clamp(0.0, 1.0);
            let rgb = hsv_to_rgb(hue, saturation, value);
            let alpha = ((radius - distance).clamp(0.0, 1.0) * 255.0).round() as u8;
            pixels.push(Color32::from_rgba_unmultiplied(
                rgb[0], rgb[1], rgb[2], alpha,
            ));
        }
    }
    ColorImage::new([size, size], pixels)
}

pub fn format_hex(rgb: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

pub fn parse_hex(text: &str) -> Option<[u8; 3]> {
    let text = text.trim().trim_start_matches('#');
    if !text.is_ascii() {
        return None;
    }
    if text.len() == 3 {
        let mut rgb = [0u8; 3];
        for (i, ch) in text.chars().enumerate() {
            let value = ch.to_digit(16)? as u8;
            rgb[i] = value * 17;
        }
        return Some(rgb);
    }
    if text.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&text[0..2], 16).ok()?;
    let g = u8::from_str_radix(&text[2..4], 16).ok()?;
    let b = u8::from_str_radix(&text[4..6], 16).ok()?;
    Some([r, g, b])
}

fn rgb_to_hsv(rgb: [u8; 3]) -> [f32; 3] {
    let r = rgb[0] as f32 / 255.0;
    let g = rgb[1] as f32 / 255.0;
    let b = rgb[2] as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let hue = if delta <= 0.00001 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / delta) % 6.0)
    } else if max == g {
        60.0 * (((b - r) / delta) + 2.0)
    } else {
        60.0 * (((r - g) / delta) + 4.0)
    };
    let saturation = if max <= 0.00001 { 0.0 } else { delta / max };
    [hue.rem_euclid(360.0), saturation, max]
}

fn hsv_to_rgb(hue: f32, saturation: f32, value: f32) -> [u8; 3] {
    let hue = hue.rem_euclid(360.0);
    let saturation = saturation.clamp(0.0, 1.0);
    let value = value.clamp(0.0, 1.0);
    let chroma = value * saturation;
    let x = chroma * (1.0 - ((hue / 60.0) % 2.0 - 1.0).abs());
    let m = value - chroma;
    let (r, g, b) = match (hue / 60.0) as i32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    [
        ((r + m) * 255.0).round() as u8,
        ((g + m) * 255.0).round() as u8,
        ((b + m) * 255.0).round() as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white_image(width: usize, height: usize) -> ColorImage {
        ColorImage::new(
            [width, height],
            vec![Color32::from_rgb(255, 255, 255); width * height],
        )
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(parse_hex("#FF8000"), Some([255, 128, 0]));
        assert_eq!(parse_hex("ff8000"), Some([255, 128, 0]));
        assert_eq!(parse_hex("#f80"), Some([255, 136, 0]));
        assert_eq!(parse_hex("nope"), None);
        assert_eq!(parse_hex("aééa"), None);
        assert_eq!(format_hex([255, 128, 0]), "#FF8000");
    }

    #[test]
    fn hsv_round_trip_keeps_primary_colors() {
        for rgb in [[255, 0, 0], [0, 255, 0], [0, 0, 255], [128, 128, 128]] {
            let hsv = rgb_to_hsv(rgb);
            let back = hsv_to_rgb(hsv[0], hsv[1], hsv[2]);
            for i in 0..3 {
                assert!((back[i] as i32 - rgb[i] as i32).abs() <= 1);
            }
        }
    }

    #[test]
    fn pen_draws_and_eraser_restores() {
        let mut edit = EditState::new(white_image(20, 20));
        edit.tool = EditTool::Pen;
        edit.set_color_rgb([255, 0, 0]);
        assert!(edit.begin_stroke([10.0, 10.0]).is_some());
        assert!(edit.extend_stroke([15.0, 10.0]).is_some());
        edit.end_stroke();
        let painted = edit.edited.pixels()[10 * 20 + 12];
        assert!(painted.r() > 200 && painted.g() < 80);
        assert!(edit.has_edits());

        edit.tool = EditTool::Eraser;
        assert!(edit.begin_stroke([10.0, 10.0]).is_some());
        assert!(edit.extend_stroke([15.0, 10.0]).is_some());
        edit.end_stroke();
        let erased = edit.edited.pixels()[10 * 20 + 12];
        assert_eq!((erased.r(), erased.g(), erased.b()), (255, 255, 255));
    }

    #[test]
    fn undo_and_clear_restore_base() {
        let mut edit = EditState::new(white_image(12, 12));
        edit.begin_stroke([6.0, 6.0]);
        edit.end_stroke();
        assert!(edit.has_edits());
        assert!(edit.undo());
        assert!(!edit.has_edits());
        assert_eq!(
            edit.edited.pixels()[6 * 12 + 6],
            Color32::from_rgb(255, 255, 255)
        );

        edit.begin_stroke([6.0, 6.0]);
        edit.end_stroke();
        assert!(edit.clear());
        assert!(!edit.has_edits());
        assert_eq!(
            edit.edited.pixels()[6 * 12 + 6],
            Color32::from_rgb(255, 255, 255)
        );
    }

    #[test]
    fn highlighter_blends_with_alpha() {
        let mut edit = EditState::new(white_image(20, 20));
        edit.tool = EditTool::Highlighter;
        edit.set_color_rgb([255, 255, 0]);
        edit.begin_stroke([10.0, 10.0]);
        edit.end_stroke();
        let pixel = edit.edited.pixels()[10 * 20 + 10];
        assert!(pixel.r() > 240);
        assert!(pixel.g() > 240);
        assert!(pixel.b() < 230);
    }

    #[test]
    fn pick_color_reads_edited_pixel() {
        let mut edit = EditState::new(white_image(4, 4));
        edit.set_color_rgb([10, 20, 30]);
        edit.begin_stroke([2.0, 2.0]);
        edit.end_stroke();
        assert_eq!(edit.pick_color([2.0, 2.0]), Some([10, 20, 30]));
    }

    #[test]
    fn restored_strokes_rebuild_edited_pixels() {
        let mut edit = EditState::new(white_image(12, 12));
        edit.set_color_rgb([255, 0, 0]);
        edit.begin_stroke([6.0, 6.0]);
        edit.end_stroke();
        let expected = edit.edited.pixels()[6 * 12 + 6];

        let mut restored = EditState::new(white_image(12, 12));
        restored.restore_strokes(edit.strokes.clone());
        assert!(restored.has_edits());
        assert_eq!(restored.edited.pixels()[6 * 12 + 6], expected);
    }

    #[test]
    fn highlighter_overlap_does_not_stack_opacity() {
        let mut edit = EditState::new(white_image(40, 20));
        edit.tool = EditTool::Highlighter;
        edit.set_color_rgb([255, 255, 0]);
        edit.begin_stroke([10.0, 10.0]);
        edit.extend_stroke([30.0, 10.0]);
        edit.extend_stroke([10.0, 10.0]);
        edit.end_stroke();
        let pixel = edit.edited.pixels()[10 * 40 + 20].to_srgba_unmultiplied();
        assert_eq!(pixel, [255, 255, 166, 255]);
    }

    #[test]
    fn drawing_on_transparent_pixels_keeps_alpha() {
        let mut edit = EditState::new(ColorImage::new([4, 4], vec![Color32::TRANSPARENT; 16]));
        edit.tool = EditTool::Pen;
        edit.set_color_rgb([255, 0, 0]);
        edit.begin_stroke([2.0, 2.0]);
        edit.end_stroke();
        let pixel = edit.edited.pixels()[2 * 4 + 2].to_srgba_unmultiplied();
        assert_eq!(pixel, [255, 0, 0, 255]);
    }

    #[test]
    fn eraser_restores_semi_transparent_alpha() {
        let base = ColorImage::new(
            [4, 4],
            vec![Color32::from_rgba_unmultiplied(0, 0, 255, 128); 16],
        );
        let mut edit = EditState::new(base);
        edit.tool = EditTool::Pen;
        edit.set_color_rgb([255, 0, 0]);
        edit.begin_stroke([2.0, 2.0]);
        edit.end_stroke();
        assert_eq!(
            edit.edited.pixels()[2 * 4 + 2].to_srgba_unmultiplied(),
            [255, 0, 0, 255]
        );
        edit.tool = EditTool::Eraser;
        edit.begin_stroke([2.0, 2.0]);
        edit.end_stroke();
        assert_eq!(
            edit.edited.pixels()[2 * 4 + 2].to_srgba_unmultiplied(),
            [0, 0, 255, 128]
        );
    }
}

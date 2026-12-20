//! Small vector icons drawn with the painter, so the app needs no icon font.

use egui::{
    Color32, CornerRadius, CursorIcon, Id, Painter, Rect, Response, Sense, Shape, Stroke,
    StrokeKind, Ui, Vec2, pos2,
};

use crate::ui::theme;

fn center_square(rect: Rect) -> Rect {
    let size = rect.width().min(rect.height());
    Rect::from_center_size(rect.center(), Vec2::splat(size))
}

/// The gallery symbol: a framed picture with a sun and mountains.
pub fn photos(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let frame = area.shrink(size * 0.10);
    let stroke = Stroke::new((size * 0.085).max(1.4), color);
    painter.rect_stroke(
        frame,
        CornerRadius::same((size * 0.16) as u8),
        stroke,
        StrokeKind::Inside,
    );
    // Sun
    painter.circle_filled(
        pos2(
            frame.left() + frame.width() * 0.30,
            frame.top() + frame.height() * 0.31,
        ),
        frame.width() * 0.085,
        color,
    );
    // Mountains
    let base_y = frame.bottom() - frame.height() * 0.14;
    let points = vec![
        pos2(frame.left() + frame.width() * 0.10, base_y),
        pos2(
            frame.left() + frame.width() * 0.40,
            frame.top() + frame.height() * 0.50,
        ),
        pos2(
            frame.left() + frame.width() * 0.58,
            frame.top() + frame.height() * 0.72,
        ),
        pos2(
            frame.left() + frame.width() * 0.72,
            frame.top() + frame.height() * 0.58,
        ),
        pos2(frame.right() - frame.width() * 0.08, base_y),
    ];
    painter.add(Shape::line(points, stroke));
}

pub fn arrow_left(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let c = area.center();
    let stroke = Stroke::new((size * 0.12).max(1.6), color);
    let w = size * 0.25;
    let h = size * 0.30;
    painter.line_segment(
        [pos2(c.x + w * 0.6, c.y - h), pos2(c.x - w * 0.6, c.y)],
        stroke,
    );
    painter.line_segment(
        [pos2(c.x - w * 0.6, c.y), pos2(c.x + w * 0.6, c.y + h)],
        stroke,
    );
}

pub fn arrow_right(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let c = area.center();
    let stroke = Stroke::new((size * 0.12).max(1.6), color);
    let w = size * 0.25;
    let h = size * 0.30;
    painter.line_segment(
        [pos2(c.x - w * 0.6, c.y - h), pos2(c.x + w * 0.6, c.y)],
        stroke,
    );
    painter.line_segment(
        [pos2(c.x + w * 0.6, c.y), pos2(c.x - w * 0.6, c.y + h)],
        stroke,
    );
}

pub fn menu(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let stroke = Stroke::new((size * 0.11).max(1.5), color);
    let left = area.left() + size * 0.12;
    let right = area.right() - size * 0.12;
    for offset in [-0.27, 0.0, 0.27] {
        let y = area.center().y + size * offset;
        painter.line_segment([pos2(left, y), pos2(right, y)], stroke);
    }
}

pub fn refresh(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let c = area.center();
    let radius = size * 0.30;
    let stroke = Stroke::new((size * 0.10).max(1.5), color);
    let start = -0.55f32;
    let sweep = 5.0f32;
    let segments = 28;
    let mut points = Vec::with_capacity(segments + 1);
    for k in 0..=segments {
        let angle = start + sweep * (k as f32 / segments as f32);
        points.push(c + Vec2::angled(angle) * radius);
    }
    let end_angle = start + sweep;
    let end = points[points.len() - 1];
    let tangent = Vec2::new(-end_angle.sin(), end_angle.cos()).normalized();
    let head = size * 0.20;
    let base = -tangent;
    for sign in [-1.0f32, 1.0] {
        let (sin, cos) = (sign * 0.85).sin_cos();
        let back = Vec2::new(base.x * cos - base.y * sin, base.x * sin + base.y * cos) * head;
        painter.line_segment([end, end + back], stroke);
    }
    painter.add(Shape::line(points, stroke));
}

pub fn search(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let stroke = Stroke::new((size * 0.11).max(1.5), color);
    let radius = size * 0.28;
    let c = area.center() - Vec2::splat(size * 0.08);
    painter.circle_stroke(c, radius, stroke);
    let d = radius * std::f32::consts::FRAC_1_SQRT_2;
    painter.line_segment(
        [c + Vec2::splat(d), c + Vec2::splat(d + size * 0.24)],
        stroke,
    );
}

/// Gallery symbol: four rounded tiles.
pub fn grid(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let gap = size * 0.12;
    let cell = (size - gap) * 0.5;
    let radius = CornerRadius::same((size * 0.10) as u8);
    for (col, row) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
        let min = area.min + Vec2::new(col * (cell + gap), row * (cell + gap));
        painter.rect_filled(Rect::from_min_size(min, Vec2::splat(cell)), radius, color);
    }
}

/// Cloud symbol used for cloud-service badges and placeholders.
pub fn cloud(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let w = area.width();
    let h = area.height();
    let cx = area.center().x;
    let cy = area.center().y + h * 0.05;
    painter.circle_filled(pos2(cx - w * 0.21, cy + h * 0.05), w * 0.19, color);
    painter.circle_filled(pos2(cx - w * 0.01, cy - h * 0.12), w * 0.25, color);
    painter.circle_filled(pos2(cx + w * 0.21, cy + h * 0.04), w * 0.20, color);
    let base = Rect::from_min_max(
        pos2(cx - w * 0.39, cy + h * 0.02),
        pos2(cx + w * 0.39, cy + h * 0.26),
    );
    painter.rect_filled(base, CornerRadius::same((w * 0.12) as u8), color);
}

/// Small cross for clearing the search box.
pub fn close(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let c = area.center();
    let r = size * 0.32;
    let stroke = Stroke::new((size * 0.13).max(1.4), color);
    painter.line_segment([pos2(c.x - r, c.y - r), pos2(c.x + r, c.y + r)], stroke);
    painter.line_segment([pos2(c.x + r, c.y - r), pos2(c.x - r, c.y + r)], stroke);
}

/// Computer monitor for the "Local only" tab.
pub fn device(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let stroke = Stroke::new((size * 0.085).max(1.4), color);
    let screen = Rect::from_min_size(
        area.min + Vec2::new(size * 0.10, size * 0.14),
        Vec2::new(size * 0.80, size * 0.54),
    );
    painter.rect_stroke(
        screen,
        CornerRadius::same((size * 0.10) as u8),
        stroke,
        StrokeKind::Inside,
    );
    let c = area.center();
    painter.line_segment(
        [
            pos2(c.x, screen.bottom()),
            pos2(c.x, area.bottom() - size * 0.16),
        ],
        stroke,
    );
    painter.line_segment(
        [
            pos2(c.x - size * 0.20, area.bottom() - size * 0.16),
            pos2(c.x + size * 0.20, area.bottom() - size * 0.16),
        ],
        stroke,
    );
}

/// Stacked photos for the Albums tab.
pub fn album(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let stroke = Stroke::new((size * 0.085).max(1.4), color);
    let back = Rect::from_min_size(
        area.min + Vec2::new(size * 0.24, size * 0.08),
        Vec2::new(size * 0.66, size * 0.66),
    );
    painter.rect_stroke(
        back,
        CornerRadius::same((size * 0.10) as u8),
        stroke,
        StrokeKind::Inside,
    );
    let front = Rect::from_min_size(
        area.min + Vec2::new(size * 0.10, size * 0.26),
        Vec2::new(size * 0.66, size * 0.66),
    );
    painter.rect_stroke(
        front,
        CornerRadius::same((size * 0.10) as u8),
        stroke,
        StrokeKind::Inside,
    );
    let base_y = front.bottom() - front.height() * 0.18;
    let points = vec![
        pos2(front.left() + front.width() * 0.16, base_y),
        pos2(
            front.left() + front.width() * 0.42,
            front.top() + front.height() * 0.42,
        ),
        pos2(
            front.left() + front.width() * 0.62,
            front.top() + front.height() * 0.66,
        ),
        pos2(front.right() - front.width() * 0.14, base_y),
    ];
    painter.add(Shape::line(points, stroke));
}

/// Five-point star for favorites. Filled when the photo is a favorite.
pub fn star(painter: &Painter, rect: Rect, color: Color32, filled: bool) {
    let area = center_square(rect);
    let size = area.width();
    let c = area.center();
    let outer = size * 0.46;
    let inner = outer * 0.42;
    let mut points = Vec::with_capacity(10);
    for k in 0..10 {
        let angle = -std::f32::consts::FRAC_PI_2 + k as f32 * std::f32::consts::PI / 5.0;
        let radius = if k % 2 == 0 { outer } else { inner };
        points.push(c + Vec2::angled(angle) * radius);
    }
    if filled {
        for k in 0..10 {
            let a = points[k];
            let b = points[(k + 1) % 10];
            painter.add(Shape::convex_polygon(vec![c, a, b], color, Stroke::NONE));
        }
    } else {
        let mut closed = points.clone();
        closed.push(points[0]);
        painter.add(Shape::line(
            closed,
            Stroke::new((size * 0.085).max(1.4), color),
        ));
    }
}

/// Broken star for disliked photos. Matches the favorite star, split in two.
pub fn broken_star(painter: &Painter, rect: Rect, color: Color32, filled: bool) {
    let area = center_square(rect);
    let size = area.width();
    let c = area.center();
    let outer = size * 0.46;
    let inner = outer * 0.42;
    let mut points = Vec::with_capacity(10);
    for k in 0..10 {
        let angle = -std::f32::consts::FRAC_PI_2 + k as f32 * std::f32::consts::PI / 5.0;
        let radius = if k % 2 == 0 { outer } else { inner };
        points.push(c + Vec2::angled(angle) * radius);
    }
    let seam = [
        points[0],
        c + Vec2::new(-size * 0.055, -size * 0.27),
        c + Vec2::new(size * 0.065, -size * 0.13),
        c + Vec2::new(-size * 0.055, size * 0.02),
        c + Vec2::new(size * 0.060, size * 0.15),
        points[5],
    ];
    let shift_left = Vec2::new(-size * 0.05, size * 0.02);
    let shift_right = Vec2::new(size * 0.05, -size * 0.02);
    let left: Vec<_> = [
        points[0], points[9], points[8], points[7], points[6], points[5], seam[4], seam[3],
        seam[2], seam[1],
    ]
    .into_iter()
    .map(|p| p + shift_left)
    .collect();
    let right: Vec<_> = [
        points[0], seam[1], seam[2], seam[3], seam[4], points[5], points[4], points[3], points[2],
        points[1],
    ]
    .into_iter()
    .map(|p| p + shift_right)
    .collect();
    if filled {
        for half in [left, right] {
            painter.add(Shape::Path(egui::epaint::PathShape {
                points: half,
                closed: true,
                fill: color,
                stroke: Stroke::NONE.into(),
            }));
        }
    } else {
        let stroke = Stroke::new((size * 0.085).max(1.4), color);
        for half in [left, right] {
            let mut closed = half;
            closed.push(closed[0]);
            painter.add(Shape::line(closed, stroke));
        }
    }
}

/// Film frame with a play symbol for videos.
pub fn film(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let stroke = Stroke::new((size * 0.085).max(1.4), color);
    let frame = Rect::from_min_size(
        area.min + Vec2::new(size * 0.08, size * 0.16),
        Vec2::new(size * 0.84, size * 0.68),
    );
    painter.rect_stroke(
        frame,
        CornerRadius::same((size * 0.10) as u8),
        stroke,
        StrokeKind::Inside,
    );
    let c = frame.center();
    let r = size * 0.16;
    let tri = vec![
        pos2(c.x - r * 0.55, c.y - r),
        pos2(c.x + r * 0.85, c.y),
        pos2(c.x - r * 0.55, c.y + r),
    ];
    painter.add(Shape::convex_polygon(tri, color, Stroke::NONE));
}

pub fn plus(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let c = area.center();
    let arm = size * 0.24;
    let stroke = Stroke::new((size * 0.10).max(1.5), color);
    painter.line_segment([pos2(c.x - arm, c.y), pos2(c.x + arm, c.y)], stroke);
    painter.line_segment([pos2(c.x, c.y - arm), pos2(c.x, c.y + arm)], stroke);
}

pub fn minus(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let c = area.center();
    let arm = size * 0.24;
    let stroke = Stroke::new((size * 0.10).max(1.5), color);
    painter.line_segment([pos2(c.x - arm, c.y), pos2(c.x + arm, c.y)], stroke);
}

/// Funnel of three short lines for the Filter button.
pub fn filter(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let c = area.center();
    let stroke = Stroke::new((size * 0.11).max(1.4), color);
    for (k, scale) in [1.0f32, 0.66, 0.34].iter().enumerate() {
        let y = c.y + (k as f32 - 1.0) * size * 0.25;
        let half = size * 0.38 * scale;
        painter.line_segment([pos2(c.x - half, y), pos2(c.x + half, y)], stroke);
    }
}

/// Three slider lines with knobs for the View options button.
/// The light theme uses outlined knobs; the dark theme uses solid knobs.
pub fn sliders(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let c = area.center();
    let half_len = size * 0.47;
    let thickness = (size * 0.078).max(1.2);
    let knob_r = size * 0.135;
    let light = theme::is_light();
    let rows = [
        (c.y - size * 0.30, 0.22f32),
        (c.y, -0.31),
        (c.y + size * 0.30, 0.22),
    ];
    for (y, knob_offset) in rows {
        let knob_x = c.x + size * knob_offset;
        if light {
            let overlap = thickness * 0.5;
            let left_end = knob_x - knob_r + overlap;
            let right_start = knob_x + knob_r - overlap;
            bar(painter, c.x - half_len, left_end, y, thickness, color);
            bar(painter, right_start, c.x + half_len, y, thickness, color);
            let radius = (knob_r - thickness * 0.5).max(1.0);
            painter.circle_stroke(pos2(knob_x, y), radius, Stroke::new(thickness, color));
        } else {
            bar(painter, c.x - half_len, c.x + half_len, y, thickness, color);
            painter.circle_filled(pos2(knob_x, y), knob_r, color);
        }
    }
}

fn bar(painter: &Painter, x0: f32, x1: f32, y: f32, thickness: f32, color: Color32) {
    if x1 <= x0 + 0.1 {
        return;
    }
    let rect = Rect::from_min_max(pos2(x0, y - thickness * 0.5), pos2(x1, y + thickness * 0.5));
    let radius = (thickness * 0.5).round().max(1.0) as u8;
    painter.rect_filled(rect, CornerRadius::same(radius), color);
}

/// Map pin for the Map tab.
pub fn map_pin(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let c = area.center();
    let head = c - Vec2::new(0.0, size * 0.10);
    let radius = size * 0.28;
    let stroke = Stroke::new((size * 0.085).max(1.4), color);
    painter.circle_stroke(head, radius, stroke);
    painter.circle_filled(head, size * 0.085, color);
    let tip = pos2(c.x, c.y + size * 0.42);
    let left = pos2(head.x - radius * 0.78, head.y + radius * 0.62);
    let right = pos2(head.x + radius * 0.78, head.y + radius * 0.62);
    painter.line_segment([left, tip], stroke);
    painter.line_segment([right, tip], stroke);
}

/// External drive symbol for library badges: a small box with a light.
pub fn external_drive(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let stroke = Stroke::new((size * 0.10).max(1.3), color);
    let body = Rect::from_min_size(
        area.min + Vec2::new(size * 0.12, size * 0.22),
        Vec2::new(size * 0.76, size * 0.56),
    );
    painter.rect_stroke(
        body,
        CornerRadius::same((size * 0.10) as u8),
        stroke,
        StrokeKind::Inside,
    );
    painter.circle_filled(
        pos2(body.right() - size * 0.16, body.center().y),
        size * 0.055,
        color,
    );
    painter.line_segment(
        [
            pos2(body.left() + size * 0.12, body.center().y),
            pos2(body.right() - size * 0.30, body.center().y),
        ],
        stroke,
    );
}

/// Network symbol for library badges: three connected nodes.
pub fn network(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let c = area.center();
    let top = pos2(c.x, area.top() + size * 0.22);
    let left = pos2(area.left() + size * 0.22, area.bottom() - size * 0.20);
    let right = pos2(area.right() - size * 0.22, area.bottom() - size * 0.20);
    let stroke = Stroke::new((size * 0.09).max(1.3), color);
    painter.line_segment([top, left], stroke);
    painter.line_segment([top, right], stroke);
    painter.line_segment([left, right], stroke);
    for node in [top, left, right] {
        painter.circle_filled(node, size * 0.12, color);
    }
}

/// Gear for the Settings button in the sidebar.
pub fn gear(painter: &Painter, rect: Rect, color: Color32) {
    let area = center_square(rect);
    let size = area.width();
    let c = area.center();
    let outer = size * 0.34;
    let stroke = Stroke::new((size * 0.095).max(1.4), color);
    painter.circle_stroke(c, outer * 0.70, stroke);
    painter.circle_stroke(c, outer * 0.30, stroke);
    for k in 0..8 {
        let angle = k as f32 * std::f32::consts::FRAC_PI_4;
        let dir = Vec2::angled(angle);
        painter.line_segment([c + dir * outer * 0.70, c + dir * outer], stroke);
    }
}

/// Circular translucent button for the viewer (previous / next / top bar controls).
pub fn round_button(
    ui: &mut Ui,
    rect: Rect,
    id: impl std::hash::Hash + std::fmt::Debug,
    base_alpha: u8,
    hover_alpha: u8,
    draw: impl FnOnce(&Painter, Rect, Color32),
) -> Response {
    let response = ui.interact(rect, Id::unique(id), Sense::click());
    let alpha = if response.hovered() {
        hover_alpha
    } else {
        base_alpha
    };
    let painter = ui.painter();
    let fill = if theme::is_light() {
        if response.hovered() {
            theme::bg_elevated_hover()
        } else {
            theme::bg_elevated()
        }
    } else {
        Color32::from_white_alpha(alpha)
    };
    let radius = rect.width().min(rect.height()) * 0.5;
    painter.circle_filled(rect.center(), radius, fill);
    if theme::is_light() {
        painter.circle_stroke(
            rect.center(),
            radius - 0.5,
            Stroke::new(1.0, theme::separator()),
        );
    }
    draw(painter, rect, theme::text());
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// Small text button used in the viewer top bar. Returns the click response.
pub fn text_button(
    ui: &mut Ui,
    rect: Rect,
    id: impl std::hash::Hash + std::fmt::Debug,
    text: &str,
) -> Response {
    let response = ui.interact(rect, Id::unique(id), Sense::click());
    let painter = ui.painter();
    if response.hovered() {
        let fill = if theme::is_light() {
            theme::bg_elevated()
        } else {
            theme::bg_elevated_hover()
        };
        painter.rect_filled(rect, CornerRadius::same(6), fill);
        if theme::is_light() {
            painter.rect_stroke(
                rect,
                CornerRadius::same(6),
                Stroke::new(1.0, theme::separator()),
                StrokeKind::Inside,
            );
        }
    }
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(13.0),
        theme::text(),
    );
    response.on_hover_cursor(CursorIcon::PointingHand)
}

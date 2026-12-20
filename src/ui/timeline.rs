//! Photos-style timeline rail for the gallery.
//!
//! A slim rail on the right edge that fades in while you browse. It shows the
//! years in the library, an accent marker for the current position, and a
//! floating month/year pill while scrolling. Click a year to jump to it, click
//! the rail to jump to that point, drag along the rail to scrub through all
//! photos, or use the chevrons to jump to the newest and oldest photos.

use std::time::Duration;

use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontId, Id, Painter, Pos2, Rect, Sense, Shape,
    Stroke, Ui, Vec2, pos2, vec2,
};

use crate::ui::gallery::{DayMark, YearMark};
use crate::ui::theme;
use crate::util;

/// Width of the hover zone at the right edge of the gallery.
const RAIL_HIT_WIDTH: f32 = 76.0;
const LABEL_RIGHT_MARGIN: f32 = 10.0;
const LABEL_HALF_HEIGHT: f32 = 10.0;
const LABEL_WIDTH: f32 = 40.0;
/// Distance of the tick line from the right edge.
const LINE_OFFSET: f32 = 58.0;
const LABEL_GAP_MAX: f32 = 28.0;
/// Content offset of the date header at the top of the view.
const DATE_ANCHOR: f32 = 14.0;
/// Seconds the rail stays visible after the last scroll.
const IDLE_HOLD: f64 = 1.8;
/// Seconds the date pill stays visible after the last scroll.
const PILL_HOLD: f64 = 1.4;
const FADE_IN: f32 = 1.0 / 0.14;
const FADE_OUT: f32 = 1.0 / 0.40;

pub struct TimelineState {
    pub offset: f32,
    pub content_height: f32,
    pub viewport_height: f32,
    /// Time of the last scroll or rail interaction (egui input time).
    pub activity: f64,
    pub last_frame: f64,
    pub generation: u64,
    /// Target for smooth scrolling (year jumps, track clicks, chevrons).
    pub target: Option<f32>,
    /// When set, the gallery applies this offset on the next frame (rail drag).
    pub drag_offset: Option<f32>,
    pub dragging: bool,
    /// 0..1 fade of the rail.
    pub alpha: f32,
    /// 0..1 fade of the floating date pill.
    pub pill_alpha: f32,
    /// Year label under the pointer while the rail is hovered.
    pub hover_year: Option<i32>,
    /// Time (Unix milliseconds) of the day group at the top of the view.
    pub current_day: i64,
}

impl Default for TimelineState {
    fn default() -> Self {
        Self {
            offset: 0.0,
            content_height: 0.0,
            viewport_height: 0.0,
            activity: 0.0,
            last_frame: 0.0,
            generation: 0,
            target: None,
            drag_offset: None,
            dragging: false,
            alpha: 0.0,
            pill_alpha: 0.0,
            hover_year: None,
            current_day: 0,
        }
    }
}

impl TimelineState {
    /// Forget scroll state, for example after a new search changed the content.
    pub fn reset(&mut self, generation: u64) {
        self.offset = 0.0;
        self.target = None;
        self.drag_offset = None;
        self.dragging = false;
        self.alpha = 0.0;
        self.pill_alpha = 0.0;
        self.hover_year = None;
        self.current_day = 0;
        self.generation = generation;
    }
}

struct Label {
    year: i32,
    /// Vertical position on the rail.
    y: f32,
    /// Content y of the first photo of this year.
    content_y: f32,
}

/// Put each year at its proportional spot on the rail, then spread the labels
/// so they never overlap and stay inside the track.
fn place_labels(years: &[YearMark], content_height: f32, top: f32, bottom: f32) -> Vec<Label> {
    let track_height = bottom - top;
    if !track_height.is_finite() || track_height <= 16.0 {
        return Vec::new();
    }
    let mut labels: Vec<Label> = years
        .iter()
        .map(|mark| {
            let fraction = if content_height > 0.0 {
                (mark.y / content_height).clamp(0.0, 1.0)
            } else {
                0.0
            };
            Label {
                year: mark.year,
                y: top + fraction * (bottom - top),
                content_y: mark.y,
            }
        })
        .collect();
    let count = labels.len();
    if count <= 1 {
        return labels;
    }
    let usable = (bottom - top).max(1.0);
    let gap = ((usable - 8.0) / (count as f32 - 1.0)).clamp(12.0, LABEL_GAP_MAX);
    for label in &mut labels {
        label.y = label.y.clamp(top + 4.0, bottom - 4.0);
    }
    for i in 1..count {
        labels[i].y = labels[i].y.max(labels[i - 1].y + gap);
    }
    for i in (0..count - 1).rev() {
        labels[i].y = labels[i].y.min(labels[i + 1].y - gap);
    }
    if let Some(first) = labels.first()
        && first.y < top + 4.0
    {
        let shift = top + 4.0 - first.y;
        for label in &mut labels {
            label.y += shift;
        }
    }
    labels
}

/// Date of the day group at the given content offset. When several dates
/// share one row, keep the first (newest) date at that y position.
fn day_at_offset(days: &[DayMark], offset: f32) -> i64 {
    let anchor = offset.max(0.0) + DATE_ANCHOR;
    let mut current = days.first().map(|day| day.time_ms).unwrap_or(0);
    let mut matched_y = f32::NEG_INFINITY;
    for day in days {
        if day.y > anchor {
            break;
        }
        if day.y > matched_y {
            current = day.time_ms;
            matched_y = day.y;
        }
    }
    current
}

fn fade(color: Color32, alpha: f32) -> Color32 {
    let a = (color.a() as f32 * alpha.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

fn chevron(painter: &Painter, center: Pos2, size: f32, up: bool, color: Color32) {
    let offset = if up { size * 0.55 } else { -size * 0.55 };
    let points = vec![
        center + vec2(-size, offset),
        center + vec2(0.0, -offset),
        center + vec2(size, offset),
    ];
    painter.add(Shape::line(points, Stroke::new(1.7, color)));
}

/// Update the rail, handle its input, and draw it over the gallery area.
#[allow(clippy::too_many_arguments)]
pub fn show(
    state: &mut TimelineState,
    ui: &mut Ui,
    area: Rect,
    content_height: f32,
    offset: f32,
    years: &[YearMark],
    days: &[DayMark],
    wheel: f32,
) {
    let ctx = ui.ctx().clone();
    let now = ctx.input(|i| i.time);
    let dt = ((now - state.last_frame).clamp(0.0, 0.1)) as f32;
    state.last_frame = now;

    let viewport_height = area.height();
    let max_offset = (content_height - viewport_height).max(0.0);

    // Any change of the scroll offset is user activity: show the rail.
    if (offset - state.offset).abs() > 0.5 && !state.dragging {
        state.activity = now;
    }
    state.offset = offset;
    state.content_height = content_height;
    state.viewport_height = viewport_height;

    if max_offset <= 0.0 || years.is_empty() || days.is_empty() || area.height() < 100.0 {
        state.alpha = 0.0;
        state.pill_alpha = 0.0;
        state.hover_year = None;
        state.current_day = days.first().map(|d| d.time_ms).unwrap_or(0);
        return;
    }

    // Layout of the rail. The track starts below the top chevron and ends
    // above the bottom chevron, so the labels never touch them.
    let track_top = area.top() + 44.0;
    let track_bottom = area.bottom() - 44.0;
    let track_height = (track_bottom - track_top).max(1.0);
    let line_x = area.right() - LINE_OFFSET;
    let label_right = area.right() - LABEL_RIGHT_MARGIN;
    let labels = place_labels(years, content_height, track_top, track_bottom);

    let strip = Rect::from_min_max(pos2(area.right() - RAIL_HIT_WIDTH, area.top()), area.max);
    let zone_hover = ui.rect_contains_pointer(strip);
    if wheel.abs() > 0.01 && ui.rect_contains_pointer(area) {
        state.activity = now;
    }

    // The date at the top of the view picks the active year and the pill.
    let current_day = day_at_offset(days, offset);
    state.current_day = current_day;

    // Which year label is under the pointer?
    state.hover_year = None;
    if zone_hover && let Some(pointer) = ctx.pointer_hover_pos() {
        for label in &labels {
            let rect = Rect::from_min_max(
                pos2(label_right - LABEL_WIDTH, label.y - LABEL_HALF_HEIGHT),
                pos2(label_right, label.y + LABEL_HALF_HEIGHT),
            );
            if rect.contains(pointer) {
                state.hover_year = Some(label.year);
                break;
            }
        }
    }

    // Rail input: click to jump, drag to scrub.
    let rail = ui.interact(strip, Id::unique("timeline_rail"), Sense::click_and_drag());

    if rail.clicked()
        && let Some(pos) = rail.interact_pointer_pos()
    {
        let mut target = None;
        for label in &labels {
            let rect = Rect::from_min_max(
                pos2(label_right - LABEL_WIDTH - 6.0, label.y - LABEL_HALF_HEIGHT),
                pos2(label_right + 4.0, label.y + LABEL_HALF_HEIGHT),
            );
            if rect.contains(pos) {
                target = Some((label.content_y - 12.0).max(0.0));
                break;
            }
        }
        let target = target.unwrap_or_else(|| {
            let fraction = ((pos.y - track_top) / track_height).clamp(0.0, 1.0);
            fraction * max_offset
        });
        state.target = Some(target.min(max_offset));
        state.activity = now;
        ctx.request_repaint();
    }
    if rail.drag_started() {
        state.dragging = true;
        state.target = None;
        state.activity = now;
    }
    if state.dragging
        && rail.dragged()
        && let Some(pos) = rail.interact_pointer_pos()
    {
        let fraction = ((pos.y - track_top) / track_height).clamp(0.0, 1.0);
        state.drag_offset = Some((fraction * max_offset).clamp(0.0, max_offset));
        state.activity = now;
    }
    if rail.drag_stopped() {
        state.dragging = false;
        state.activity = now;
    }

    // The selector knob follows the pointer over the rail and while dragging.
    let follow_y = if state.dragging {
        rail.interact_pointer_pos()
            .map(|pos| pos.y)
            .or_else(|| ctx.pointer_hover_pos().map(|pos| pos.y))
    } else if zone_hover {
        ctx.pointer_hover_pos().map(|pos| pos.y)
    } else {
        None
    };
    let selector_y = follow_y.map(|y| y.clamp(track_top, track_bottom));
    let selector_fraction = selector_y.map(|y| ((y - track_top) / track_height).clamp(0.0, 1.0));
    let preview_day = selector_fraction.map(|fraction| day_at_offset(days, fraction * max_offset));
    let active_day = preview_day.unwrap_or(current_day);
    let active_year = util::local_year(active_day);

    // Chevrons at the top and bottom jump to the newest and oldest photos.
    let chevron_size = 22.0;
    let chevron_x = area.right() - LABEL_RIGHT_MARGIN - LABEL_WIDTH * 0.5;
    let chevrons = [
        (
            Rect::from_center_size(
                pos2(chevron_x, area.top() + 16.0),
                Vec2::splat(chevron_size),
            ),
            true,
        ),
        (
            Rect::from_center_size(
                pos2(chevron_x, area.bottom() - 16.0),
                Vec2::splat(chevron_size),
            ),
            false,
        ),
    ];
    let mut chevron_hover: Option<bool> = None;
    if zone_hover || state.alpha > 0.2 {
        for (rect, up) in chevrons {
            let response = ui.interact(rect, Id::unique(("timeline_chevron", up)), Sense::click());
            if response.hovered() {
                chevron_hover = Some(up);
            }
            if response.clicked() {
                state.target = Some(if up { 0.0 } else { max_offset });
                state.activity = now;
                ctx.request_repaint();
            }
        }
    }
    if chevron_hover.is_some() || zone_hover || state.dragging {
        ctx.set_cursor_icon(CursorIcon::PointingHand);
    }

    // Fade the rail in on activity and out after a short hold.
    let holding = (now - state.activity) < IDLE_HOLD;
    let want_rail = state.dragging || zone_hover || holding || state.target.is_some();
    let target_alpha = if want_rail { 1.0 } else { 0.0 };
    if (target_alpha - state.alpha).abs() > 0.001 {
        let rate = if target_alpha > state.alpha {
            FADE_IN
        } else {
            FADE_OUT
        };
        let step = rate * dt.max(0.001);
        state.alpha = if target_alpha > state.alpha {
            (state.alpha + step).min(target_alpha)
        } else {
            (state.alpha - step).max(target_alpha)
        };
    } else {
        state.alpha = target_alpha;
    }

    // The floating date pill shows while scrolling, scrubbing or hovering the rail.
    let pill_wanted = state.dragging || selector_y.is_some() || (now - state.activity) < PILL_HOLD;
    let target_pill = if pill_wanted { 1.0 } else { 0.0 };
    if (target_pill - state.pill_alpha).abs() > 0.001 {
        let rate = if target_pill > state.pill_alpha {
            1.0 / 0.12
        } else {
            1.0 / 0.35
        };
        let step = rate * dt.max(0.001);
        state.pill_alpha = if target_pill > state.pill_alpha {
            (state.pill_alpha + step).min(target_pill)
        } else {
            (state.pill_alpha - step).max(target_pill)
        };
    } else {
        state.pill_alpha = target_pill;
    }

    // Draw the rail.
    if state.alpha > 0.004 {
        let alpha = state.alpha;
        let near = zone_hover || state.dragging;
        let painter = ui.painter().with_clip_rect(area);

        let line_alpha = alpha * if near { 0.42 } else { 0.26 };
        painter.line_segment(
            [pos2(line_x, track_top), pos2(line_x, track_bottom)],
            Stroke::new(1.0, fade(theme::text_dim(), line_alpha)),
        );

        for label in &labels {
            let is_active = label.year == active_year;
            let is_hovered = state.hover_year == Some(label.year);
            let tick_color = fade(theme::text_dim(), alpha * if near { 0.85 } else { 0.58 });
            painter.line_segment(
                [pos2(line_x - 3.0, label.y), pos2(line_x + 3.0, label.y)],
                Stroke::new(1.2, tick_color),
            );
            let label_rect = Rect::from_min_max(
                pos2(label_right - LABEL_WIDTH, label.y - LABEL_HALF_HEIGHT),
                pos2(label_right, label.y + LABEL_HALF_HEIGHT),
            );
            if is_hovered {
                painter.rect_filled(
                    label_rect.expand2(vec2(4.0, 1.0)),
                    CornerRadius::same(5),
                    fade(theme::bg_tile_hover(), alpha),
                );
            }
            let base = if is_active || is_hovered {
                theme::text()
            } else {
                theme::text_dim()
            };
            let label_alpha = alpha;
            painter.text(
                pos2(label_right, label.y),
                Align2::RIGHT_CENTER,
                label.year.to_string(),
                FontId::proportional(12.0),
                fade(base, label_alpha),
            );
        }

        // Accent marker at the current scroll position.
        let fraction = (offset / max_offset).clamp(0.0, 1.0);
        let indicator_height = 22.0;
        let indicator_y = (track_top + fraction * track_height).clamp(
            track_top + indicator_height * 0.5,
            track_bottom - indicator_height * 0.5,
        );
        let indicator =
            Rect::from_center_size(pos2(line_x, indicator_y), vec2(3.0, indicator_height));
        painter.rect_filled(
            indicator,
            CornerRadius::same(2),
            fade(theme::accent(), alpha),
        );

        // Selector knob under the pointer, with a preview of its date.
        if let Some(selector_y) = selector_y {
            let center = pos2(line_x, selector_y);
            painter.circle_filled(center, 8.0, fade(theme::bg_elevated(), alpha));
            painter.circle_stroke(center, 7.0, Stroke::new(1.5, fade(theme::text(), alpha)));
            painter.circle_filled(center, 4.0, fade(theme::accent(), alpha));
        }

        // Chevrons.
        for (rect, up) in chevrons {
            let hovered = chevron_hover == Some(up);
            if hovered {
                painter.circle_filled(rect.center(), 11.0, fade(theme::bg_tile_hover(), alpha));
            }
            let color = fade(
                if hovered {
                    theme::text()
                } else {
                    theme::text_dim()
                },
                alpha * 0.95,
            );
            chevron(&painter, rect.center(), 4.2, up, color);
        }
    }

    // Floating date pill, for example "June 2022".
    if state.pill_alpha > 0.004 {
        let pill_alpha = state.pill_alpha;
        let text = util::month_year_label(active_day);
        let text_color = fade(theme::text(), pill_alpha);
        let galley = ui
            .painter()
            .layout_no_wrap(text, theme::bold(13.0), text_color);
        let padding = vec2(12.0, 7.0);
        let size = galley.size() + padding * 2.0;
        let fraction = (offset / max_offset).clamp(0.0, 1.0);
        let center_y = selector_y
            .unwrap_or(track_top + fraction * track_height)
            .clamp(
                area.top() + size.y * 0.5 + 8.0,
                area.bottom() - size.y * 0.5 - 8.0,
            );
        let right = area.right() - RAIL_HIT_WIDTH - 4.0;
        let left = (right - size.x).max(area.left() + 8.0);
        let rect = Rect::from_min_size(pos2(left, center_y - size.y * 0.5), size);
        let painter = ui.painter().with_clip_rect(area);
        painter.rect_filled(
            rect.translate(vec2(0.0, 2.0)),
            CornerRadius::same(8),
            Color32::from_black_alpha((pill_alpha * 80.0) as u8),
        );
        painter.rect_filled(
            rect,
            CornerRadius::same(8),
            fade(theme::bg_elevated(), pill_alpha),
        );
        painter.galley(rect.min + padding, galley, text_color);
    }

    // Wake up again while fading, or when the hold time is over.
    if (state.alpha - target_alpha).abs() > 0.001 || (state.pill_alpha - target_pill).abs() > 0.001
    {
        ctx.request_repaint_after(Duration::from_millis(16));
    } else if state.alpha > 0.0 && !zone_hover && !state.dragging && state.target.is_none() {
        let remaining = (IDLE_HOLD - (now - state.activity)).max(0.0);
        if remaining > 0.0 {
            ctx.request_repaint_after(Duration::from_secs_f32(remaining.min(0.5) as f32));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(time_ms: i64, y: f32) -> DayMark {
        DayMark { time_ms, y }
    }

    #[test]
    fn day_at_offset_reads_the_day_group_at_the_top() {
        let days = vec![day(1000, 0.0), day(500, 300.0), day(100, 600.0)];
        assert_eq!(day_at_offset(&days, 0.0), 1000);
        assert_eq!(day_at_offset(&days, 250.0), 1000);
        assert_eq!(day_at_offset(&days, 290.0), 500);
        assert_eq!(day_at_offset(&days, 700.0), 100);
    }

    #[test]
    fn day_at_offset_prefers_the_newest_date_sharing_a_row() {
        let days = vec![day(1000, 0.0), day(500, 0.0), day(100, 300.0)];
        assert_eq!(day_at_offset(&days, 0.0), 1000);
        assert_eq!(day_at_offset(&days, 100.0), 1000);
        assert_eq!(day_at_offset(&days, 250.0), 1000);
        assert_eq!(day_at_offset(&days, 300.0), 100);
    }
}

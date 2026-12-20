use std::time::Duration;

use egui::{
    Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Layout, Painter, Rect, RichText,
    ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};

use crate::app::{
    AlbumCover, AlbumInfo, AppHealth, BunneryApp, DEFAULT_TILE_SIZE, DateFilter, FavoriteItem,
    KindFilter, SelectionDrag, SelectionDragStage, SourceFilter, Tab, TouchTileMenu, ViewMode,
};
use crate::cloud::{self, CloudProvider};
use crate::model::Photo;
use crate::ui::{icons, theme};
use crate::util;

const PAD_X: f32 = 32.0;
/// Right gutter that holds the timeline rail.
const PAD_RIGHT: f32 = 92.0;
const GAP: f32 = 8.0;
const HEADER_H: f32 = 46.0;
const TOP_PAD: f32 = 0.0;
const BOTTOM_PAD: f32 = 48.0;
/// How long a finger must stay still before touch selection starts.
const TOUCH_SELECT_HOLD: f64 = 0.25;

#[derive(Clone)]
pub struct HeaderLabel {
    pub text: String,
    pub short: String,
    /// X position where the chip starts, relative to the grid origin.
    pub x: f32,
}

#[derive(Clone)]
pub enum RowKind {
    /// Date chips for dates that start in this row.
    Header { labels: Vec<HeaderLabel> },
    /// Range of positions in the filtered list.
    Tiles { start: usize, end: usize },
}

#[derive(Clone)]
pub struct GridRow {
    pub y: f32,
    pub h: f32,
    pub kind: RowKind,
    /// Vertical borders between date segments that share a row.
    pub dividers: Vec<f32>,
}

/// A year in the library, with the content y where it starts.
pub struct YearMark {
    pub year: i32,
    pub y: f32,
}

/// A day group, with the content y of its header.
pub struct DayMark {
    pub time_ms: i64,
    pub y: f32,
}

/// Virtualized grid layout: day headers and rows of tiles. `rects` holds the
/// place of each item (x, y, width, height) relative to the grid origin.
/// Only rows inside the scroll viewport are drawn.
pub struct GridLayout {
    pub rows: Vec<GridRow>,
    pub year_marks: Vec<YearMark>,
    pub day_marks: Vec<DayMark>,
    pub rects: Vec<(f32, f32, f32, f32)>,
    pub total_height: f32,
    /// Right edge of the tile area, before the timeline gutter.
    pub content_right: f32,
}

fn item_aspect(width: u32, height: u32) -> f32 {
    if width > 0 && height > 0 {
        (width as f32 / height as f32).clamp(0.35, 3.5)
    } else {
        1.0
    }
}

/// Give portraits slightly more height than square photos, and landscapes
/// slightly less, while keeping each photo's shape.
fn river_scale(aspect: f32) -> f32 {
    (1.0 + (1.0 - aspect) * 0.12).clamp(0.88, 1.10)
}

/// Place one row of shaped tiles. Returns the y position for the next row.
#[allow(clippy::too_many_arguments)]
fn place_row(
    rects: &mut [(f32, f32, f32, f32)],
    rows: &mut Vec<GridRow>,
    y: f32,
    start: usize,
    end: usize,
    aspects: &[f32],
    row_h: f32,
    available: f32,
    center: bool,
) -> f32 {
    let mut heights = Vec::with_capacity(end - start);
    let mut row_height = 0.0f32;
    let mut width_total = GAP * (end - start - 1) as f32;
    for &raw_aspect in &aspects[start..end] {
        let aspect = raw_aspect.clamp(0.35, 3.5);
        let h = (row_h * river_scale(aspect)).max(24.0);
        // The width limit stays low enough that the row-width formulas in
        // River and Fill stay exact even for very narrow portrait photos.
        let w = (aspect * h).max(12.0);
        heights.push(h);
        width_total += w;
        row_height = row_height.max(h);
    }
    let mut x = PAD_X
        + if center {
            ((available - width_total).max(0.0)) * 0.5
        } else {
            0.0
        };
    for (offset, &raw_aspect) in aspects[start..end].iter().enumerate() {
        let aspect = raw_aspect.clamp(0.35, 3.5);
        let h = heights[offset];
        let w = (aspect * h).max(12.0);
        // Center tiles in the row so larger portraits extend a little above
        // and below their neighbors.
        let tile_y = y + (row_height - h) * 0.5;
        rects[start + offset] = (x, tile_y, w, h);
        x += w + GAP;
    }
    rows.push(GridRow {
        y,
        h: row_height + GAP,
        kind: RowKind::Tiles { start, end },
        dividers: Vec::new(),
    });
    y + row_height + GAP
}

struct DayGroup {
    start: usize,
    end: usize,
    time_ms: i64,
    label: String,
    short_label: String,
}

fn build_day_groups(times: &[i64], now_ms: i64) -> Vec<DayGroup> {
    let mut days = Vec::new();
    let mut i = 0usize;
    while i < times.len() {
        let time = times[i];
        let start = i;
        // Times are sorted newest first. Compare with local midnight once
        // per day instead of converting every timestamp to local time.
        if let Some(day_start_ms) = util::local_day_start_ms(time) {
            while i < times.len() && times[i] >= day_start_ms {
                i += 1;
            }
        } else {
            let bucket = util::day_bucket(time);
            while i < times.len() && util::day_bucket(times[i]) == bucket {
                i += 1;
            }
        }
        days.push(DayGroup {
            start,
            end: i,
            time_ms: time,
            label: util::day_label(time, now_ms),
            short_label: util::short_day_label(time, now_ms),
        });
    }
    days
}

/// Split a tile row into date segments: (day index, segment start, segment end).
fn row_segments(start: usize, end: usize, days: &[DayGroup]) -> Vec<(usize, usize, usize)> {
    let first = days
        .partition_point(|day| day.start <= start)
        .saturating_sub(1);
    let mut segments = Vec::new();
    for (day_index, day) in days.iter().enumerate().skip(first) {
        if day.start >= end {
            break;
        }
        let segment_start = start.max(day.start);
        let segment_end = end.min(day.end);
        if segment_start < segment_end {
            segments.push((day_index, segment_start, segment_end));
        }
    }
    segments
}

/// Add a header row before the tile row when a date starts in this row.
fn begin_row(rows: &mut Vec<GridRow>, y: &mut f32, has_header: bool) -> Option<(usize, f32)> {
    if !has_header {
        return None;
    }
    let header_y = *y;
    let index = rows.len();
    rows.push(GridRow {
        y: header_y,
        h: HEADER_H,
        kind: RowKind::Header { labels: Vec::new() },
        dividers: Vec::new(),
    });
    *y += HEADER_H;
    Some((index, header_y))
}

#[allow(clippy::too_many_arguments)]
fn finish_row(
    rows: &mut [GridRow],
    rects: &[(f32, f32, f32, f32)],
    header: Option<(usize, f32)>,
    days: &[DayGroup],
    segments: &[(usize, usize, usize)],
    day_marks: &mut Vec<DayMark>,
    year_marks: &mut Vec<YearMark>,
) {
    let Some((header_index, header_y)) = header else {
        return;
    };
    let labels = segments
        .iter()
        .filter(|(day_index, segment_start, _)| *segment_start == days[*day_index].start)
        .map(|(day_index, segment_start, _)| HeaderLabel {
            text: days[*day_index].label.clone(),
            short: days[*day_index].short_label.clone(),
            x: rects[*segment_start].0,
        })
        .collect();
    rows[header_index].kind = RowKind::Header { labels };
    let tiles_index = rows.len() - 1;
    for (_, segment_start, _) in segments.iter().skip(1) {
        rows[tiles_index]
            .dividers
            .push(rects[*segment_start].0 - GAP * 0.5);
    }
    for (day_index, segment_start, _) in segments {
        let day = &days[*day_index];
        if *segment_start == day.start {
            day_marks.push(DayMark {
                time_ms: day.time_ms,
                y: header_y,
            });
            let year = util::local_year(day.time_ms);
            if year_marks.last().map(|mark| mark.year) != Some(year) {
                year_marks.push(YearMark { year, y: header_y });
            }
        }
    }
}

impl GridLayout {
    pub fn compute(
        photos: &[Photo],
        filtered: &[usize],
        width: f32,
        now_ms: i64,
        target_tile: f32,
        mode: ViewMode,
    ) -> Self {
        let times: Vec<i64> = filtered
            .iter()
            .map(|&i| photos[i].timeline_time())
            .collect();
        let aspects: Vec<f32> = filtered
            .iter()
            .map(|&i| item_aspect(photos[i].width, photos[i].height))
            .collect();
        Self::compute_times(&times, &aspects, width, now_ms, target_tile, mode)
    }

    /// Build the grid from item times and aspect ratios, for mixed views.
    /// Items flow continuously across date boundaries so spare space in a row
    /// is filled by the next day instead of leaving a mostly empty row.
    pub fn compute_times(
        times: &[i64],
        aspects: &[f32],
        width: f32,
        now_ms: i64,
        target_tile: f32,
        mode: ViewMode,
    ) -> Self {
        let available = (width - PAD_X - PAD_RIGHT).max(1.0);
        let target = target_tile.clamp(72.0, 320.0);
        let mut rows: Vec<GridRow> = Vec::new();
        let mut year_marks: Vec<YearMark> = Vec::new();
        let mut day_marks: Vec<DayMark> = Vec::new();
        let mut rects: Vec<(f32, f32, f32, f32)> =
            vec![(PAD_X, TOP_PAD, target, target); times.len()];
        let mut y = TOP_PAD;
        let days = build_day_groups(times, now_ms);

        match mode {
            ViewMode::Square => {
                let cols = (((available + GAP) / (target + GAP)).floor() as usize).max(1);
                let tile = ((available - GAP * (cols as f32 - 1.0)) / cols as f32)
                    .floor()
                    .max(48.0);
                // Keep each date group together when it fits in one row. Split
                // a group only when it has more items than one row can hold.
                let mut row_ranges: Vec<(usize, usize)> = Vec::new();
                let mut open_start: Option<usize> = None;
                let mut open_len = 0usize;
                for day in &days {
                    let mut chunk_start = day.start;
                    while chunk_start < day.end {
                        let remaining = day.end - chunk_start;
                        let chunk_len = remaining.min(cols);
                        let chunk_end = chunk_start + chunk_len;
                        if chunk_len == cols {
                            if let Some(start) = open_start.take() {
                                row_ranges.push((start, start + open_len));
                                open_len = 0;
                            }
                            row_ranges.push((chunk_start, chunk_end));
                        } else {
                            if open_len > 0
                                && open_len + chunk_len > cols
                                && let Some(start) = open_start.take()
                            {
                                row_ranges.push((start, start + open_len));
                                open_len = 0;
                            }
                            if open_start.is_none() {
                                open_start = Some(chunk_start);
                            }
                            open_len += chunk_len;
                        }
                        chunk_start = chunk_end;
                    }
                }
                if let Some(start) = open_start.take() {
                    row_ranges.push((start, start + open_len));
                }
                for (start, end) in row_ranges {
                    let segments = row_segments(start, end, &days);
                    let has_header = segments.iter().any(|(day_index, segment_start, _)| {
                        *segment_start == days[*day_index].start
                    });
                    let header = begin_row(&mut rows, &mut y, has_header);
                    let tile_y = y;
                    for (col, rect) in rects[start..end].iter_mut().enumerate() {
                        *rect = (PAD_X + col as f32 * (tile + GAP), tile_y, tile, tile);
                    }
                    rows.push(GridRow {
                        y: tile_y,
                        h: tile + GAP,
                        kind: RowKind::Tiles { start, end },
                        dividers: Vec::new(),
                    });
                    finish_row(
                        &mut rows,
                        &rects,
                        header,
                        &days,
                        &segments,
                        &mut day_marks,
                        &mut year_marks,
                    );
                    y = tile_y + tile + GAP;
                }
            }
            ViewMode::River => {
                let n = times.len();
                if n > 0 {
                    let mut prefix_aspect = vec![0.0f32; n + 1];
                    for k in 0..n {
                        let aspect = aspects[k].clamp(0.35, 3.5);
                        prefix_aspect[k + 1] = prefix_aspect[k] + aspect * river_scale(aspect);
                    }
                    let mut day_of = vec![0usize; n];
                    for (day_index, day) in days.iter().enumerate() {
                        day_of[day.start..day.end].fill(day_index);
                    }
                    // A date group is atomic when all its items fit in a row at
                    // the target height. Large groups still have to wrap.
                    let day_atomic: Vec<bool> = days
                        .iter()
                        .map(|day| {
                            let count = (day.end - day.start) as f32;
                            let sum = prefix_aspect[day.end] - prefix_aspect[day.start];
                            sum * target + GAP * (count - 1.0) <= available + 0.01
                        })
                        .collect();
                    let mut j = 0usize;
                    while j < n {
                        let first_day = day_of[j];
                        let mut end;
                        let mut aspect_sum;
                        if days[first_day].start == j && day_atomic[first_day] {
                            end = days[first_day].end;
                            aspect_sum = prefix_aspect[end] - prefix_aspect[j];
                        } else {
                            let aspect = aspects[j].clamp(0.35, 3.5);
                            aspect_sum = aspect * river_scale(aspect);
                            end = j + 1;
                        }
                        while end < n {
                            let count = (end - j) as f32;
                            let width_at_target = aspect_sum * target + GAP * (count - 1.0);
                            if width_at_target >= available {
                                break;
                            }
                            let next_day_index = day_of[end];
                            let next_day = &days[next_day_index];
                            if next_day.start == end && day_atomic[next_day_index] {
                                let group_end = next_day.end;
                                let group_sum = prefix_aspect[group_end] - prefix_aspect[end];
                                let total_count = (group_end - j) as f32;
                                let total_sum = aspect_sum + group_sum;
                                let natural_h =
                                    (available - GAP * (total_count - 1.0)) / total_sum.max(0.1);
                                if natural_h < 48.0 {
                                    break;
                                }
                                end = group_end;
                                aspect_sum = total_sum;
                            } else {
                                let aspect = aspects[end].clamp(0.35, 3.5);
                                aspect_sum += aspect * river_scale(aspect);
                                end += 1;
                            }
                        }
                        let count = (end - j) as f32;
                        let natural_h = (available - GAP * (count - 1.0)) / aspect_sum.max(0.1);
                        // Completed rows fill the width. The last row keeps the
                        // thumbnail size and stays left-aligned.
                        let row_h = natural_h.min(target).max(48.0);
                        let segments = row_segments(j, end, &days);
                        let has_header = segments.iter().any(|(day_index, segment_start, _)| {
                            *segment_start == days[*day_index].start
                        });
                        let header = begin_row(&mut rows, &mut y, has_header);
                        y = place_row(
                            &mut rects, &mut rows, y, j, end, aspects, row_h, available, false,
                        );
                        finish_row(
                            &mut rows,
                            &rects,
                            header,
                            &days,
                            &segments,
                            &mut day_marks,
                            &mut year_marks,
                        );
                        j = end;
                    }
                }
            }
            ViewMode::Fill => {
                // Choose row breaks for the whole list so each row can stretch
                // to the width without becoming very tall or short, and small
                // date groups can share a row.
                let n = times.len();
                if n > 0 {
                    let max_h = target * 1.8;
                    let min_h = (target * 0.45).max(48.0);
                    // Rows that need a little more height may fill the width.
                    // Very small groups stay capped and centered instead of
                    // growing into one huge thumbnail.
                    let fill_limit = (target * 3.2).min(400.0);
                    let mut prefix = vec![0.0f32; n + 1];
                    for k in 0..n {
                        let aspect = aspects[k].clamp(0.35, 3.5);
                        prefix[k + 1] = prefix[k] + aspect * river_scale(aspect);
                    }
                    let mut day_of = vec![0usize; n];
                    for (day_index, day) in days.iter().enumerate() {
                        day_of[day.start..day.end].fill(day_index);
                    }
                    // Do not split a small date group between rows when the
                    // whole group can fit in one row without overflow.
                    let day_atomic: Vec<bool> = days
                        .iter()
                        .map(|day| {
                            let count = day.end - day.start;
                            if count > 24 {
                                return false;
                            }
                            let count = count as f32;
                            let sum = (prefix[day.end] - prefix[day.start]).max(0.1);
                            let natural_h = (available - GAP * (count - 1.0)) / sum;
                            natural_h >= min_h
                        })
                        .collect();
                    let solve = |require_pairs: bool| {
                        let mut cost = vec![f32::INFINITY; n + 1];
                        let mut prev = vec![0usize; n + 1];
                        cost[0] = 0.0;
                        let min_count = if require_pairs && n >= 2 { 2 } else { 1 };
                        for a in 0..n {
                            if !cost[a].is_finite() {
                                continue;
                            }
                            let limit = (a + 24).min(n);
                            let first = a + min_count;
                            if first > limit {
                                continue;
                            }
                            for b in first..=limit {
                                if b < n {
                                    let day_index = day_of[b];
                                    if day_atomic[day_index] && b > days[day_index].start {
                                        continue;
                                    }
                                }
                                if require_pairs && n - b == 1 {
                                    continue;
                                }
                                let count = (b - a) as f32;
                                let sum = (prefix[b] - prefix[a]).max(0.1);
                                let natural_h = (available - GAP * (count - 1.0)) / sum;
                                if b > a + 1 && natural_h < min_h {
                                    break;
                                }
                                let capped = natural_h.min(max_h).max(min_h);
                                let ratio = capped / target;
                                let mut row_cost = (ratio - 1.0).powi(2) * count;
                                if natural_h > max_h {
                                    let used = (sum * capped + GAP * (count - 1.0)).min(available);
                                    let gap = (available - used) / available;
                                    row_cost += 1.0 + gap * 4.0;
                                }
                                let total = cost[a] + row_cost;
                                if total < cost[b] {
                                    cost[b] = total;
                                    prev[b] = a;
                                }
                            }
                        }
                        (cost, prev)
                    };
                    let (cost, prev) = solve(true);
                    let (_, prev) = if n > 1 && !cost[n].is_finite() {
                        solve(false)
                    } else {
                        (cost, prev)
                    };
                    let mut splits = Vec::new();
                    let mut b = n;
                    while b > 0 {
                        let a = prev[b];
                        splits.push((a, b));
                        b = a;
                    }
                    splits.reverse();
                    for (j, end) in splits {
                        let count = (end - j) as f32;
                        let sum = (prefix[end] - prefix[j]).max(0.1);
                        let natural_h = (available - GAP * (count - 1.0)) / sum;
                        let (row_h, center) = if natural_h <= max_h || natural_h <= fill_limit {
                            (natural_h.max(min_h), false)
                        } else {
                            (max_h, true)
                        };
                        let segments = row_segments(j, end, &days);
                        let has_header = segments.iter().any(|(day_index, segment_start, _)| {
                            *segment_start == days[*day_index].start
                        });
                        let header = begin_row(&mut rows, &mut y, has_header);
                        y = place_row(
                            &mut rects, &mut rows, y, j, end, aspects, row_h, available, center,
                        );
                        finish_row(
                            &mut rows,
                            &rects,
                            header,
                            &days,
                            &segments,
                            &mut day_marks,
                            &mut year_marks,
                        );
                    }
                }
            }
        }

        Self {
            rows,
            year_marks,
            day_marks,
            rects,
            total_height: (y + BOTTOM_PAD).max(10.0),
            content_right: PAD_X + available,
        }
    }
}

pub fn show(app: &mut BunneryApp, ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let popup_was_open = egui::Popup::is_any_open(&ctx);
    let text_edit_was_focused = ctx.text_edit_focused();
    let map_bubble_was_open = app.map.bubble_open();
    // Escape closes the delete dialog first. Consume it so the same key press
    // does not also close settings or hide the sidebar labels.
    if ctx.input(|i| i.key_pressed(egui::Key::Escape))
        && app.delete_confirm.is_some()
        && !popup_was_open
    {
        app.delete_confirm = None;
        ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Escape))
        && app.delete_confirm.is_none()
        && !popup_was_open
        && (app.filter_open || app.view_open || app.create_open)
    {
        app.filter_open = false;
        app.view_open = false;
        app.create_open = false;
        ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Escape))
        && app.touch_selection_mode
        && app.delete_confirm.is_none()
        && !app.settings_open
        && !popup_was_open
    {
        app.clear_selection();
        ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    }
    if app.tab == Tab::Albums {
        app.ensure_albums();
    }
    let progress = update_sidebar_animation(app, &ctx);
    let floating = progress > 0.001;
    egui::Panel::left("nav_rail")
        .resizable(false)
        .exact_size(56.0)
        .show_separator_line(false)
        .frame(egui::Frame::NONE.fill(theme::bg_sidebar()))
        .show(ui, |ui| {
            if !floating {
                let full = ui.available_rect_before_wrap();
                sidebar_contents(app, &ctx, ui, full, 0.0);
            }
        });

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(theme::bg()))
        .show(ui, |ui| {
            top_bar(app, &ctx, ui);
            let now_ms = chrono::Local::now().timestamp_millis();
            header(app, ui);
            match app.tab {
                Tab::Map => crate::map::show(app, &ctx, ui),
                Tab::Albums if app.open_album.is_none() => albums_view(app, &ctx, ui),
                Tab::Albums => {
                    if app.album_items.is_empty() {
                        empty_state(app, &ctx, ui);
                    } else {
                        grid(app, &ctx, ui, now_ms);
                    }
                }
                Tab::Videos => videos_view(app, &ctx, ui),
                Tab::Favorites => {
                    if app.favorite_items.is_empty() {
                        empty_state(app, &ctx, ui);
                    } else {
                        grid(app, &ctx, ui, now_ms);
                    }
                }
                Tab::Gallery => {
                    if app.gallery_items.is_empty() {
                        empty_state(app, &ctx, ui);
                    } else {
                        grid(app, &ctx, ui, now_ms);
                    }
                }
                _ => {
                    if app.filtered.is_empty() {
                        empty_state(app, &ctx, ui);
                    } else {
                        grid(app, &ctx, ui, now_ms);
                    }
                }
            }
        });
    if floating {
        floating_sidebar(app, &ctx, progress);
    }
    delete_dialog(app, &ctx);
    // Escape hides the sidebar labels when no dialog, settings panel,
    // popup, map bubble or text field has already used it.
    if ctx.input(|i| i.key_pressed(egui::Key::Escape))
        && app.delete_confirm.is_none()
        && !app.settings_open
        && !popup_was_open
        && !text_edit_was_focused
        && !map_bubble_was_open
        && app.sidebar_expanded
    {
        app.sidebar_expanded = false;
        app.sidebar_last_click = None;
        ctx.request_repaint();
    }
    if !app.importing
        && let Some(text) = app.import_notice.as_deref()
    {
        notice_toast(&ctx, text);
    }
}

/// Show the last action result in a floating pill so it stays readable at
/// every window width.
fn notice_toast(ctx: &egui::Context, text: &str) {
    let screen = ctx.content_rect();
    let max_width = (screen.width() - 120.0).clamp(220.0, 720.0);
    egui::Area::new(egui::Id::unique("app_notice_toast"))
        .order(egui::Order::Tooltip)
        .interactable(false)
        .anchor(egui::Align2::CENTER_BOTTOM, vec2(0.0, -28.0))
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(theme::floating_fill())
                .stroke(Stroke::new(1.0, theme::separator()))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(16, 10))
                .show(ui, |ui| {
                    ui.set_max_width(max_width - 32.0);
                    ui.label(RichText::new(text).color(theme::text()).size(13.0));
                });
        });
}

pub const SIDEBAR_COLLAPSED: f32 = 56.0;
const SIDEBAR_EXPANDED: f32 = 220.0;

fn sidebar_ease(progress: f32) -> f32 {
    let p = progress.clamp(0.0, 1.0);
    p * p * (3.0 - 2.0 * p)
}

/// Current sidebar width, also used to place the Settings panel beside the rail.
pub fn sidebar_width(progress: f32) -> f32 {
    SIDEBAR_COLLAPSED + (SIDEBAR_EXPANDED - SIDEBAR_COLLAPSED) * sidebar_ease(progress)
}

fn update_sidebar_animation(app: &mut BunneryApp, ctx: &egui::Context) -> f32 {
    let dt = ctx.input(|i| i.stable_dt).clamp(0.0, 0.05);
    let target = if app.sidebar_expanded { 1.0 } else { 0.0 };
    let factor = 1.0 - (-dt * 14.0).exp();
    app.sidebar_progress += (target - app.sidebar_progress) * factor;
    if (target - app.sidebar_progress).abs() < 0.002 {
        app.sidebar_progress = target;
    } else {
        ctx.request_repaint();
    }
    app.sidebar_progress.clamp(0.0, 1.0)
}

fn floating_sidebar(app: &mut BunneryApp, ctx: &egui::Context, progress: f32) {
    let screen = ctx.content_rect();
    let ease = sidebar_ease(progress);
    let width = sidebar_width(progress);
    let full = Rect::from_min_size(screen.min, Vec2::new(width, screen.height()));

    egui::Area::new(egui::Id::unique("floating_sidebar"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let _ = ui.allocate_exact_size(full.size(), Sense::hover());
            let paint_rect = Rect::from_min_size(
                pos2(screen.left() - 16.0, screen.top()),
                Vec2::new(width + 16.0, screen.height()),
            );
            let painter = ui.painter();
            theme::floating_panel(painter, paint_rect);
            sidebar_contents(app, ctx, ui, full, ease);
        });
}

fn sidebar_contents(
    app: &mut BunneryApp,
    ctx: &egui::Context,
    ui: &mut Ui,
    full: Rect,
    reveal: f32,
) {
    let reveal = reveal.clamp(0.0, 1.0);
    let icon_x = full.left() + 28.0;
    let text_x = full.left() + 60.0;
    let row_x = full.left() + 8.0;
    let row_w = (full.width() - 16.0).max(40.0);
    let painter = ui.painter().with_clip_rect(full);

    // Photos brand tile at the top of the rail.
    let brand_center = pos2(icon_x, full.top() + 32.0);
    let brand = Rect::from_center_size(brand_center, Vec2::splat(28.0));
    painter.rect_filled(
        brand,
        CornerRadius::same(8),
        Color32::from_rgb(70, 150, 255),
    );
    icons::photos(&painter, brand.shrink(5.5), Color32::WHITE);
    if reveal > 0.01 {
        painter.text(
            pos2(text_x, brand_center.y + 0.5),
            Align2::LEFT_CENTER,
            "Bunnery",
            theme::bold(15.0),
            theme::with_alpha(theme::text(), reveal),
        );
    }

    // Explicit labels control. It makes the two-click gesture easy to find.
    let toggle_y = full.top() + 76.0;
    let toggle_rect = Rect::from_min_size(pos2(row_x, toggle_y - 18.0), Vec2::new(row_w, 36.0));
    let toggle = ui.interact(
        toggle_rect,
        egui::Id::unique("sidebar_toggle_labels"),
        Sense::click(),
    );
    let toggle_hovered = toggle.hovered();
    if toggle_hovered {
        painter.rect_filled(toggle_rect, CornerRadius::same(10), theme::bg_elevated());
    }
    let toggle_color = if toggle_hovered {
        theme::text()
    } else {
        theme::text_dim()
    };
    let menu_rect = Rect::from_center_size(pos2(icon_x, toggle_y), Vec2::splat(16.0));
    icons::menu(&painter, menu_rect, toggle_color);
    if reveal > 0.01 {
        painter.text(
            pos2(text_x, toggle_y),
            Align2::LEFT_CENTER,
            "Hide labels",
            FontId::proportional(13.5),
            theme::with_alpha(toggle_color, reveal),
        );
    }
    let toggle = toggle
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(if app.sidebar_expanded {
            "Hide sidebar labels"
        } else {
            "Show sidebar labels (or click a tab twice)"
        });
    if toggle.clicked() {
        app.sidebar_expanded = !app.sidebar_expanded;
        app.sidebar_last_click = None;
        ctx.request_repaint();
    }

    // Page tabs: Gallery, Local only, Cloud only, Albums, Favorites, Videos, Map.
    let tabs = [
        (Tab::Gallery, "Gallery"),
        (Tab::Local, "Local only"),
        (Tab::Cloud, "Cloud only"),
        (Tab::Albums, "Albums"),
        (Tab::Favorites, "Favorites"),
        (Tab::Videos, "Videos"),
        (Tab::Map, "Map"),
    ];
    // Reduce row spacing on short windows so the tabs never overlap the
    // bottom rail controls.
    let tabs_top = full.top() + 102.0;
    let refresh_top = full.bottom() - 130.0;
    let tab_pitch = ((refresh_top - tabs_top - 6.0) / tabs.len() as f32).clamp(38.0, 48.0);
    let tab_row_height = (tab_pitch - 8.0).clamp(30.0, 40.0);
    for (index, (tab, tip)) in tabs.iter().enumerate() {
        let center_y = tabs_top + (index as f32 + 0.5) * tab_pitch;
        let row_rect = Rect::from_min_size(
            pos2(row_x, center_y - tab_row_height * 0.5),
            Vec2::new(row_w, tab_row_height),
        );
        let response = ui.interact(
            row_rect,
            egui::Id::unique(("nav_tab", index)),
            Sense::click(),
        );
        let hovered = response.hovered();
        let active = app.tab == *tab;
        if active || hovered {
            painter.rect_filled(
                row_rect,
                CornerRadius::same(10),
                if active {
                    theme::bg_elevated()
                } else {
                    theme::bg_tile_hover()
                },
            );
        }
        if active {
            let bar = Rect::from_min_size(
                pos2(full.left() + 4.0, center_y - 9.0),
                Vec2::new(3.0, 18.0),
            );
            painter.rect_filled(bar, CornerRadius::same(2), theme::accent());
        }
        let color = if active || hovered {
            theme::text()
        } else {
            theme::text_dim()
        };
        let icon_rect = Rect::from_center_size(pos2(icon_x, center_y), Vec2::splat(20.0));
        match tab {
            Tab::Gallery => icons::grid(&painter, icon_rect, color),
            Tab::Local => icons::device(&painter, icon_rect, color),
            Tab::Cloud => icons::cloud(&painter, icon_rect, color),
            Tab::Albums => icons::album(&painter, icon_rect, color),
            Tab::Favorites => icons::star(&painter, icon_rect, color, active),
            Tab::Videos => icons::film(&painter, icon_rect, color),
            Tab::Map => icons::map_pin(&painter, icon_rect, color),
        }
        if reveal > 0.01 {
            painter.text(
                pos2(text_x, center_y),
                Align2::LEFT_CENTER,
                *tip,
                FontId::proportional(14.0),
                theme::with_alpha(color, reveal),
            );
        }
        let hint = if app.sidebar_expanded {
            format!("{tip}\nClick twice to hide labels")
        } else {
            format!("{tip}\nClick twice to show labels")
        };
        let response = response
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(hint);
        // Two clicks on the same icon or label within half a second toggle the
        // labels. A later click starts a new pair.
        if response.clicked() {
            let now = ctx.input(|i| i.time);
            let same_twice = app
                .sidebar_last_click
                .is_some_and(|(last_index, last_time)| {
                    last_index == index && now >= last_time && now - last_time <= 0.5
                });
            if same_twice {
                if app.tab != *tab {
                    app.set_tab(*tab);
                }
                app.sidebar_expanded = !app.sidebar_expanded;
                app.sidebar_last_click = None;
                ctx.request_repaint();
            } else {
                app.set_tab(*tab);
                app.sidebar_last_click = Some((index, now));
            }
        }
    }

    // Bottom of the rail: refresh, index status and settings.
    let bottom = full.bottom();

    let refresh_center = pos2(icon_x, bottom - 110.0);
    let refresh_rect = Rect::from_min_size(pos2(row_x, bottom - 130.0), Vec2::new(row_w, 40.0));
    let indexing = app.indexing;
    let refresh = ui.interact(
        refresh_rect,
        egui::Id::unique("sidebar_refresh"),
        if indexing {
            Sense::hover()
        } else {
            Sense::click()
        },
    );
    let refresh_hovered = !indexing && refresh.hovered();
    if refresh_hovered {
        painter.rect_filled(refresh_rect, CornerRadius::same(10), theme::bg_tile_hover());
    }
    icons::refresh(
        &painter,
        Rect::from_center_size(refresh_center, Vec2::splat(18.0)),
        if indexing {
            theme::text_dim()
        } else {
            theme::text()
        },
    );
    if reveal > 0.01 {
        painter.text(
            pos2(text_x, refresh_center.y),
            Align2::LEFT_CENTER,
            "Refresh",
            FontId::proportional(14.0),
            theme::with_alpha(
                if refresh_hovered {
                    theme::text()
                } else {
                    theme::text_dim()
                },
                reveal,
            ),
        );
    }
    let refresh = if indexing {
        refresh
    } else {
        refresh.on_hover_cursor(CursorIcon::PointingHand)
    };
    let refresh = refresh.on_hover_text("Refresh (F5)");
    if refresh.clicked() {
        app.start_refresh(ctx);
    }

    let status = app.status();
    let dot_center = pos2(icon_x, bottom - 70.0);
    let status_rect = Rect::from_min_size(pos2(row_x, bottom - 84.0), Vec2::new(row_w, 28.0));
    let dot_resp = ui.interact(
        status_rect,
        egui::Id::unique("sidebar_status"),
        Sense::hover(),
    );
    let dot_color = match status.health {
        AppHealth::Ok => theme::status_ok(),
        AppHealth::Warning => theme::status_warning(),
        AppHealth::Error => theme::status_error(),
        AppHealth::Scanning => theme::accent(),
    };
    painter.circle_stroke(dot_center, 9.5, Stroke::new(1.4, theme::separator()));
    painter.circle_filled(dot_center, 4.5, dot_color);
    if reveal > 0.01 {
        painter.text(
            pos2(text_x, dot_center.y),
            Align2::LEFT_CENTER,
            "Status",
            FontId::proportional(14.0),
            theme::with_alpha(theme::text_dim(), reveal),
        );
    }
    let _ = dot_resp.on_hover_text(status.tooltip);

    let settings_center = pos2(icon_x, bottom - 32.0);
    let settings_rect = Rect::from_min_size(pos2(row_x, bottom - 52.0), Vec2::new(row_w, 40.0));
    let settings = ui.interact(
        settings_rect,
        egui::Id::unique("sidebar_settings"),
        Sense::click(),
    );
    let settings_hovered = settings.hovered();
    if app.settings_open || settings_hovered {
        painter.rect_filled(
            settings_rect,
            CornerRadius::same(10),
            if app.settings_open {
                theme::bg_elevated()
            } else {
                theme::bg_tile_hover()
            },
        );
    }
    if app.settings_open {
        let bar = Rect::from_min_size(
            pos2(full.left() + 4.0, settings_center.y - 9.0),
            Vec2::new(3.0, 18.0),
        );
        painter.rect_filled(bar, CornerRadius::same(2), theme::accent());
    }
    icons::gear(
        &painter,
        Rect::from_center_size(settings_center, Vec2::splat(17.0)),
        if app.settings_open || settings_hovered {
            theme::text()
        } else {
            theme::text_dim()
        },
    );
    if reveal > 0.01 {
        let color = if app.settings_open || settings_hovered {
            theme::text()
        } else {
            theme::text_dim()
        };
        painter.text(
            pos2(text_x, settings_center.y),
            Align2::LEFT_CENTER,
            "Settings",
            FontId::proportional(14.0),
            theme::with_alpha(color, reveal),
        );
    }
    let settings = settings
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text("Settings: version info, maintenance and help");
    if settings.clicked() {
        app.settings_open = !app.settings_open;
        app.settings_confirm = None;
    }
}

fn top_bar(app: &mut BunneryApp, ctx: &egui::Context, ui: &mut Ui) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 64.0), Sense::hover());
    ui.painter().text(
        pos2(rect.left() + 22.0, rect.center().y + 1.0),
        Align2::LEFT_CENTER,
        "Photos",
        theme::bold(16.0),
        theme::text(),
    );

    // Search pill, centered in the window.
    let search_width = (rect.width() - 340.0).clamp(220.0, 540.0);
    let mut search_rect = Rect::from_center_size(
        pos2(rect.center().x, rect.center().y),
        Vec2::new(search_width, 38.0),
    );
    if search_rect.left() < rect.left() + 110.0 {
        search_rect = search_rect.translate(vec2(rect.left() + 110.0 - search_rect.left(), 0.0));
    }
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("top_bar_search")
            .max_rect(search_rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    search_box(app, ctx, &mut child, search_width);

    // Create / Import button at the top right, like the native Photos app.
    let label = if app.importing {
        "Importing…"
    } else {
        "Create / Import"
    };
    let content_color = if app.importing {
        Color32::from_white_alpha(160)
    } else {
        Color32::WHITE
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), theme::bold(14.0), content_color);
    let button_w = (galley.size().x + 16.0 + 14.0 + 7.0 + 18.0).max(110.0);
    let button_rect = Rect::from_center_size(
        pos2(rect.right() - 22.0 - button_w * 0.5, rect.center().y),
        vec2(button_w, 38.0),
    );
    let response = ui.interact(
        button_rect,
        egui::Id::unique("import_button"),
        Sense::click(),
    );
    let hovered = response.hovered() && !app.importing;
    let fill = if app.create_open && !app.importing {
        Color32::from_rgb(48, 148, 255)
    } else if app.importing {
        Color32::from_rgb(35, 68, 105)
    } else if hovered {
        Color32::from_rgb(48, 148, 255)
    } else {
        Color32::from_rgb(0, 120, 212)
    };
    ui.painter()
        .rect_filled(button_rect, CornerRadius::same(19), fill);
    let plus_center = pos2(button_rect.left() + 23.0, button_rect.center().y);
    let plus_radius = 7.0;
    let plus_stroke = Stroke::new(2.2, content_color);
    ui.painter().line_segment(
        [
            pos2(plus_center.x - plus_radius, plus_center.y),
            pos2(plus_center.x + plus_radius, plus_center.y),
        ],
        plus_stroke,
    );
    ui.painter().line_segment(
        [
            pos2(plus_center.x, plus_center.y - plus_radius),
            pos2(plus_center.x, plus_center.y + plus_radius),
        ],
        plus_stroke,
    );
    ui.painter().galley(
        pos2(
            button_rect.left() + 37.0,
            button_rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        content_color,
    );
    let clicked = response.clicked() && !app.importing;
    let response = if app.importing {
        response
    } else {
        response.on_hover_cursor(CursorIcon::PointingHand)
    };
    let tip = if app.importing {
        "Importing photos and videos…".to_string()
    } else {
        "Import photos and videos, or take a screenshot".to_string()
    };
    let _ = response.on_hover_text(tip);
    if clicked {
        app.create_open = !app.create_open;
        app.filter_open = false;
        app.view_open = false;
    }

    // View options button and Filter pill sit left of Import, like Photos.
    let view_size = 38.0f32;
    let view_rect = Rect::from_center_size(
        pos2(button_rect.left() - 12.0 - view_size * 0.5, rect.center().y),
        Vec2::splat(view_size),
    );
    let filter_galley =
        ui.painter()
            .layout_no_wrap("Filter".to_string(), theme::bold(13.5), theme::text());
    let active_filters = app.active_filter_count();
    let filter_w = 14.0
        + 16.0
        + 7.0
        + filter_galley.size().x
        + 12.0
        + if active_filters > 0 { 20.0 } else { 0.0 };
    let filter_rect = Rect::from_min_size(
        pos2(view_rect.left() - 10.0 - filter_w, rect.center().y - 19.0),
        vec2(filter_w, 38.0),
    );
    // View options button.
    let view_response = ui.interact(
        view_rect,
        egui::Id::unique("view_options_button"),
        Sense::click(),
    );
    let view_hovered = view_response.hovered();
    ui.painter().rect_filled(
        view_rect,
        CornerRadius::same(19),
        if app.view_open || view_hovered {
            theme::bg_elevated_hover()
        } else {
            theme::bg_elevated()
        },
    );
    icons::sliders(
        ui.painter(),
        Rect::from_center_size(view_rect.center(), Vec2::splat(18.0)),
        if app.view_open || view_hovered {
            theme::text()
        } else {
            theme::text_dim()
        },
    );
    let view_response = view_response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text("View options: zoom and layout");
    if view_response.clicked() {
        app.view_open = !app.view_open;
        app.filter_open = false;
        app.create_open = false;
    }
    // Filter pill.
    let filter_response = ui.interact(
        filter_rect,
        egui::Id::unique("filter_button"),
        Sense::click(),
    );
    let filter_hovered = filter_response.hovered();
    ui.painter().rect_filled(
        filter_rect,
        CornerRadius::same(19),
        if app.filter_open {
            theme::bg_tile_hover()
        } else if filter_hovered || active_filters > 0 {
            theme::bg_elevated_hover()
        } else {
            theme::bg_elevated()
        },
    );
    let filter_icon = Rect::from_center_size(
        pos2(filter_rect.left() + 22.0, filter_rect.center().y),
        Vec2::splat(16.0),
    );
    icons::filter(
        ui.painter(),
        filter_icon,
        if app.filter_open || filter_hovered {
            theme::text()
        } else {
            theme::text_dim()
        },
    );
    ui.painter().galley(
        pos2(
            filter_icon.right() + 7.0,
            filter_rect.center().y - filter_galley.size().y * 0.5,
        ),
        filter_galley,
        theme::text(),
    );
    if active_filters > 0 {
        let dot_center = pos2(filter_rect.right() - 20.0, filter_rect.center().y);
        ui.painter().circle_filled(dot_center, 9.0, theme::accent());
        ui.painter().text(
            dot_center,
            Align2::CENTER_CENTER,
            active_filters.to_string(),
            theme::bold(11.0),
            Color32::WHITE,
        );
    }
    let filter_response = filter_response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text("Filter by kind, date, favorites, location and source");
    if filter_response.clicked() {
        app.filter_open = !app.filter_open;
        app.view_open = false;
        app.create_open = false;
    }

    // Progress or the result message sits just left of the Import button.
    let status = if app.importing {
        let (done, total) = app.import_progress;
        if total > 0 {
            Some(format!(
                "Importing {} of {}…",
                util::format_count(done),
                util::format_count(total)
            ))
        } else {
            Some("Looking for photos and videos…".to_string())
        }
    } else {
        None
    };
    if let Some(text) = status {
        let text_clip = Rect::from_min_max(
            pos2(
                (search_rect.right() + 14.0).max(rect.left() + 110.0),
                rect.top(),
            ),
            pos2(filter_rect.left() - 14.0, rect.bottom()),
        );
        if text_clip.width() > 40.0 {
            let painter = ui.painter().with_clip_rect(text_clip);
            painter.text(
                pos2(text_clip.right(), rect.center().y),
                Align2::RIGHT_CENTER,
                text,
                FontId::proportional(13.0),
                if app.importing {
                    theme::text_dim()
                } else {
                    theme::text()
                },
            );
        }
    }

    if app.filter_open {
        filter_popup(app, ctx, filter_rect);
    }
    if app.view_open {
        view_popup(app, ctx, view_rect);
    }
    if app.create_open {
        create_popup(app, ctx, button_rect);
    }
}

fn popup_frame() -> egui::Frame {
    // Same floating-surface style as the expanded sidebar, map list and Settings.
    egui::Frame::NONE
        .fill(theme::floating_fill())
        .stroke(Stroke::new(1.0, theme::separator()))
        .corner_radius(CornerRadius::same(theme::PANEL_RADIUS))
        .inner_margin(egui::Margin::same(16))
}

fn popup_heading(ui: &mut Ui, text: &str) {
    ui.add_space(2.0);
    ui.label(
        RichText::new(text)
            .font(theme::bold(13.0))
            .color(theme::text()),
    );
    ui.add_space(4.0);
}

fn create_popup(app: &mut BunneryApp, ctx: &egui::Context, anchor: Rect) {
    let screen = ctx.content_rect();
    let width = 250.0f32;
    let total_w = width + 32.0;
    let x = (anchor.right() - total_w).clamp(
        screen.left() + 8.0,
        (screen.right() - total_w - 8.0).max(screen.left() + 8.0),
    );
    let pos = pos2(x, anchor.bottom() + 8.0);
    let mut action = None;
    let area = egui::Area::new(egui::Id::unique("create_popup"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            popup_frame().show(ui, |ui| {
                ui.set_width(width);
                popup_heading(ui, "Create or import");
                let import = ui.add_sized(
                    [width, 34.0],
                    egui::Button::new(RichText::new("Import photos and videos…").size(13.0)),
                );
                if import
                    .on_hover_text(
                        "Copy photos and videos from a folder, network share or connected device",
                    )
                    .clicked()
                {
                    action = Some(false);
                }
                ui.add_space(8.0);
                let screenshot = ui.add_sized(
                    [width, 34.0],
                    egui::Button::new(RichText::new("Take a screenshot").size(13.0)),
                );
                if screenshot
                    .on_hover_text(
                        "Open the Windows screenshot tool, then edit and save in Bunnery",
                    )
                    .clicked()
                {
                    action = Some(true);
                }
            });
        });
    match action {
        Some(true) => {
            app.create_open = false;
            app.start_screenshot(ctx);
        }
        Some(false) => {
            app.create_open = false;
            app.import_from_folders(ctx);
        }
        None => {}
    }
    if app.create_open
        && ctx.input(|i| i.pointer.any_click())
        && let Some(pointer) = ctx.input(|i| i.pointer.interact_pos())
        && !area.response.rect.contains(pointer)
        && !anchor.contains(pointer)
    {
        app.create_open = false;
    }
}

fn filter_popup(app: &mut BunneryApp, ctx: &egui::Context, anchor: Rect) {
    let screen = ctx.content_rect();
    let width = 296.0f32;
    // The frame adds 16 px of inner margin on each side.
    let total_w = width + 32.0;
    let x = anchor.left().clamp(
        screen.left() + 8.0,
        (screen.right() - total_w - 8.0).max(screen.left() + 8.0),
    );
    let pos = pos2(x, anchor.bottom() + 8.0);
    let max_inner_height = (screen.bottom() - pos.y - 8.0 - 32.0).max(140.0);
    let mut changed = false;
    let area = egui::Area::new(egui::Id::unique("filter_popup"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            popup_frame().show(ui, |ui| {
                ui.set_width(width);
                egui::ScrollArea::vertical()
                    .id_salt("filter_popup_scroll")
                    .max_height(max_inner_height)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_width(width);
                        popup_heading(ui, "Kind");
                        ui.horizontal(|ui| {
                            for kind in [KindFilter::All, KindFilter::Photos, KindFilter::Videos] {
                                if ui
                                    .selectable_value(&mut app.kind_filter, kind, kind.label())
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                        });
                        ui.add_space(10.0);
                        popup_heading(ui, "Date");
                        ui.horizontal_wrapped(|ui| {
                            for date in [
                                DateFilter::Any,
                                DateFilter::Today,
                                DateFilter::Last7Days,
                                DateFilter::Last30Days,
                                DateFilter::ThisYear,
                                DateFilter::LastYear,
                            ] {
                                if ui
                                    .selectable_value(&mut app.date_filter, date, date.label())
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                        });
                        ui.add_space(4.0);
                        let year_text = match app.date_filter {
                            DateFilter::Year(year) => format!("Year {year}"),
                            _ => "Pick a year…".to_string(),
                        };
                        egui::ComboBox::from_id_salt("filter_year")
                            .selected_text(year_text)
                            .width(150.0)
                            .show_ui(ui, |ui| {
                                let years = app.years.clone();
                                for year in years {
                                    if ui
                                        .selectable_value(
                                            &mut app.date_filter,
                                            DateFilter::Year(year),
                                            year.to_string(),
                                        )
                                        .changed()
                                    {
                                        changed = true;
                                    }
                                }
                            });
                        ui.add_space(10.0);
                        popup_heading(ui, "Saved in");
                        ui.horizontal(|ui| {
                            for source in
                                [SourceFilter::All, SourceFilter::Local, SourceFilter::Cloud]
                            {
                                if ui
                                    .selectable_value(
                                        &mut app.source_filter,
                                        source,
                                        source.label(),
                                    )
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                        });
                        ui.add_space(10.0);
                        if ui
                            .selectable_label(app.favorites_only, "Favorites only")
                            .clicked()
                        {
                            app.favorites_only = !app.favorites_only;
                            changed = true;
                        }
                        if ui
                            .selectable_label(app.with_location_only, "With location only")
                            .clicked()
                        {
                            app.with_location_only = !app.with_location_only;
                            changed = true;
                        }
                        ui.add_space(10.0);
                        ui.separator();
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let count = app.active_filter_count();
                            let clear = ui.add_enabled(
                                count > 0,
                                egui::Button::new(RichText::new("Clear filters").color(
                                    if count > 0 {
                                        theme::text()
                                    } else {
                                        theme::text_dim()
                                    },
                                )),
                            );
                            if clear.clicked() {
                                app.clear_filters();
                                changed = true;
                            }
                            if count > 0 {
                                ui.label(
                                    RichText::new(format!(
                                        "{count} {} active",
                                        if count == 1 { "filter" } else { "filters" }
                                    ))
                                    .color(theme::text_dim())
                                    .size(12.0),
                                );
                            }
                        });
                    });
            });
        });

    if changed {
        app.filter_changed(ctx);
    }
    // Close when the user clicks outside the popup and its button.
    if ctx.input(|i| i.pointer.any_click())
        && let Some(pointer) = ctx.input(|i| i.pointer.interact_pos())
        && !area.response.rect.contains(pointer)
        && !anchor.contains(pointer)
    {
        app.filter_open = false;
    }
}

fn view_popup(app: &mut BunneryApp, ctx: &egui::Context, anchor: Rect) {
    let screen = ctx.content_rect();
    let width = 272.0f32;
    let total_w = width + 32.0;
    let x = (anchor.right() - total_w).clamp(
        screen.left() + 8.0,
        (screen.right() - total_w - 8.0).max(screen.left() + 8.0),
    );
    let pos = pos2(x, anchor.bottom() + 8.0);
    let mut changed = false;
    let area = egui::Area::new(egui::Id::unique("view_popup"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .show(ctx, |ui| {
            popup_frame().show(ui, |ui| {
                ui.set_width(width);
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Zoom")
                            .font(theme::bold(13.0))
                            .color(theme::text()),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .small_button(RichText::new("Reset to default").size(12.0))
                            .on_hover_text("Reset zoom to default (192 px)")
                            .clicked()
                        {
                            app.tile_size = DEFAULT_TILE_SIZE;
                            changed = true;
                        }
                    });
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let slider_changed = ui
                        .scope(|ui| {
                            let visuals = ui.visuals_mut();
                            visuals.widgets.inactive.bg_fill = theme::separator();
                            visuals.widgets.hovered.bg_fill = theme::text_dim();
                            visuals.widgets.active.bg_fill = theme::text();
                            visuals.selection.bg_fill = theme::accent();
                            let slider = egui::Slider::new(&mut app.tile_size, 96.0..=320.0)
                                .show_value(false);
                            ui.add_sized([width - 76.0, 20.0], slider).changed()
                        })
                        .inner;
                    if slider_changed {
                        changed = true;
                    }
                    ui.label(
                        RichText::new(format!("{:.0} px", app.tile_size))
                            .color(theme::text_dim())
                            .size(12.0),
                    );
                });
                ui.add_space(12.0);
                popup_heading(ui, "Layout");
                ui.horizontal(|ui| {
                    let square = ui.selectable_value(
                        &mut app.view_mode,
                        ViewMode::Square,
                        "Square",
                    );
                    if square.changed() {
                        changed = true;
                    }
                    let river =
                        ui.selectable_value(&mut app.view_mode, ViewMode::River, "River");
                    if river.changed() {
                        changed = true;
                    }
                    let fill =
                        ui.selectable_value(&mut app.view_mode, ViewMode::Fill, "Fill");
                    if fill.changed() {
                        changed = true;
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new("River keeps each photo's shape. Fill stretches rows to the width.")
                        .color(theme::text_dim())
                        .size(12.0),
                );
                ui.add_space(10.0);
                popup_heading(ui, "Duplicates");
                let mut group = app.group_duplicates;
                if ui
                    .checkbox(&mut group, "Group identical cloud and local files")
                    .on_hover_text(
                        "Show a local file and cloud copies with the same bytes as one item. Actions use the local file.",
                    )
                    .changed()
                {
                    app.set_group_duplicates(ctx, group);
                }
            });
        });

    if changed {
        app.view_changed(ctx);
    }
    if ctx.input(|i| i.pointer.any_click())
        && let Some(pointer) = ctx.input(|i| i.pointer.interact_pos())
        && !area.response.rect.contains(pointer)
        && !anchor.contains(pointer)
    {
        app.view_open = false;
    }
}

fn search_box(app: &mut BunneryApp, ctx: &egui::Context, ui: &mut Ui, width: f32) {
    let before = app.query.clone();
    let (outer, _) = ui.allocate_exact_size(Vec2::new(width, 38.0), Sense::hover());
    let radius = CornerRadius::same(19);
    ui.painter()
        .rect_filled(outer, radius, theme::bg_elevated());

    let inner = Rect::from_min_max(
        outer.min + vec2(14.0, 0.0),
        pos2(outer.right() - 10.0, outer.bottom()),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("gallery_search")
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    child.spacing_mut().item_spacing.x = 9.0;

    let (icon_rect, _) = child.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
    icons::search(child.painter(), icon_rect, theme::text_dim());

    let hint = match app.tab {
        Tab::Albums if app.open_album.is_none() => "Search albums",
        Tab::Videos => "Search videos",
        Tab::Map => "Search for photos",
        _ => "Search for photos",
    };
    let clear_width = if app.query.is_empty() { 0.0 } else { 26.0 };
    let desired = (inner.width() - 16.0 - 9.0 - clear_width - 2.0).max(60.0);
    let response = child.add(
        egui::TextEdit::singleline(&mut app.query)
            .frame(egui::Frame::NONE)
            .hint_text(RichText::new(hint).color(theme::text_dim()))
            .font(FontId::proportional(14.0))
            .text_color(theme::text())
            .align(Align2::LEFT_CENTER)
            .desired_width(desired),
    );

    if app.focus_search {
        response.request_focus();
        app.focus_search = false;
    }
    if response.has_focus() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.query.clear();
        response.surrender_focus();
    }

    if clear_width > 0.0 {
        let clear_rect = Rect::from_center_size(
            pos2(outer.right() - 22.0, outer.center().y),
            Vec2::splat(22.0),
        );
        let clear = ui.interact(
            clear_rect,
            egui::Id::unique("gallery_search_clear"),
            Sense::click(),
        );
        if clear.hovered() {
            ui.painter()
                .circle_filled(clear_rect.center(), 10.0, theme::bg_elevated_hover());
        }
        icons::close(
            ui.painter(),
            clear_rect.shrink(6.5),
            if clear.hovered() {
                theme::text()
            } else {
                theme::text_dim()
            },
        );
        if clear.clicked() {
            app.query.clear();
            response.request_focus();
        }
    }

    if response.has_focus() {
        ui.painter().rect_stroke(
            outer,
            radius,
            Stroke::new(1.0, theme::accent().gamma_multiply(0.75)),
            StrokeKind::Inside,
        );
    }

    if app.query != before {
        app.recompute_filter();
        app.scroll_generation += 1;
    }
}

fn header(app: &mut BunneryApp, ui: &mut Ui) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 62.0), Sense::hover());
    let title_y = rect.top() + 34.0;
    let mut title_x = rect.left() + PAD_X;
    let album_open = app.tab == Tab::Albums && app.open_album.is_some();
    if album_open {
        let back_rect = Rect::from_center_size(pos2(title_x + 16.0, title_y), Vec2::splat(32.0));
        let back = ui.interact(back_rect, egui::Id::unique("album_back"), Sense::click());
        if back.hovered() {
            ui.painter()
                .circle_filled(back_rect.center(), 16.0, theme::bg_tile_hover());
        }
        icons::arrow_left(
            ui.painter(),
            back_rect.shrink(8.0),
            if back.hovered() {
                theme::text()
            } else {
                theme::text_dim()
            },
        );
        let back = back
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text("Back to albums");
        if back.clicked() {
            app.close_album();
        }
        title_x += 42.0;
    }

    let title_text = if album_open {
        app.open_album
            .as_ref()
            .map(|(_, name)| name.clone())
            .unwrap_or_default()
    } else {
        app.tab.title().to_string()
    };
    let title_size = if album_open { 26.0 } else { 32.0 };
    let painter = ui.painter();
    let title = painter.layout_no_wrap(title_text, theme::bold(title_size), theme::text());
    let title_width = title.size().x;
    painter.galley(
        pos2(title_x, title_y - title.size().y * 0.5),
        title,
        theme::text(),
    );

    // Date chip for the grid tabs.
    let photo_tab = matches!(
        app.tab,
        Tab::Gallery | Tab::Local | Tab::Cloud | Tab::Favorites | Tab::Albums
    );
    let grid_has_items = match app.tab {
        Tab::Gallery => !app.gallery_items.is_empty(),
        Tab::Favorites => !app.favorite_items.is_empty(),
        Tab::Albums => !app.album_items.is_empty(),
        Tab::Local | Tab::Cloud => !app.filtered.is_empty(),
        _ => false,
    };
    let has_items = grid_has_items;
    if photo_tab && has_items {
        let day_ms = if app.timeline.current_day > 0 {
            app.timeline.current_day
        } else {
            first_item_time(app)
        };
        let chip_text = util::date_label(day_ms);
        let text_color = theme::text();
        let galley = painter.layout_no_wrap(chip_text, theme::bold(13.0), text_color);
        let chip = Rect::from_min_size(
            pos2(title_x + title_width + 14.0, title_y - 15.0),
            vec2(galley.size().x + 26.0, 30.0),
        );
        painter.rect_filled(chip, CornerRadius::same(15), theme::bg_elevated());
        painter.galley(
            pos2(chip.left() + 13.0, chip.center().y - galley.size().y * 0.5),
            galley,
            text_color,
        );
    }

    // Right side: count and a small spinner while the index updates.
    let right = rect.right() - PAD_RIGHT;
    let mut x = right;
    if app.indexing {
        let spinner_rect = Rect::from_center_size(pos2(x - 8.0, title_y), Vec2::splat(16.0));
        draw_spinner(painter, spinner_rect, ui.input(|i| i.time));
        x -= 26.0;
    }
    let query = app.query.trim().to_lowercase();
    let count_text = match app.tab {
        Tab::Albums if !album_open => {
            let count = app
                .albums
                .iter()
                .filter(|a| query.is_empty() || a.name.to_lowercase().contains(&query))
                .count();
            format!(
                "{} {}",
                util::format_count(count),
                if count == 1 { "album" } else { "albums" }
            )
        }
        Tab::Albums => {
            let count = app.album_items.len();
            format!(
                "{} {}",
                util::format_count(count),
                if count == 1 { "item" } else { "items" }
            )
        }
        Tab::Videos => {
            let count = app.filtered_videos.len();
            format!(
                "{} {}",
                util::format_count(count),
                if count == 1 { "video" } else { "videos" }
            )
        }
        Tab::Favorites => {
            let count = app.favorite_items.len();
            if count == 0 && app.indexing {
                if app.progress_found > 0 {
                    format!(
                        "Finding items… {} found",
                        util::format_count(app.progress_found)
                    )
                } else {
                    "Finding items…".to_string()
                }
            } else {
                format!(
                    "{} {}",
                    util::format_count(count),
                    if count == 1 { "item" } else { "items" }
                )
            }
        }
        Tab::Gallery => {
            let count = app.gallery_items.len();
            if count == 0 && app.indexing {
                if app.progress_found > 0 {
                    format!(
                        "Finding items… {} found",
                        util::format_count(app.progress_found)
                    )
                } else {
                    "Finding items…".to_string()
                }
            } else {
                format!(
                    "{} {}",
                    util::format_count(count),
                    if count == 1 { "item" } else { "items" }
                )
            }
        }
        Tab::Map => {
            let now_ms = chrono::Local::now().timestamp_millis();
            let mut located = 0usize;
            for photo in &app.photos {
                if app.locations.contains_key(&photo.key())
                    && app.passes_filters_at(photo, false, now_ms)
                {
                    located += 1;
                }
            }
            for video in &app.videos {
                if app.locations.contains_key(&video.key())
                    && app.passes_filters_at(video, true, now_ms)
                {
                    located += 1;
                }
            }
            format!(
                "{} {}",
                util::format_count(located),
                if located == 1 {
                    "item with location"
                } else {
                    "items with location"
                }
            )
        }
        _ => {
            let count = app.filtered.len();
            if count == 0 && app.indexing {
                if app.progress_found > 0 {
                    format!(
                        "Finding photos… {} found",
                        util::format_count(app.progress_found)
                    )
                } else {
                    "Finding photos…".to_string()
                }
            } else {
                format!(
                    "{} {}",
                    util::format_count(count),
                    if count == 1 { "item" } else { "items" }
                )
            }
        }
    };
    let count = painter.layout_no_wrap(count_text, FontId::proportional(13.0), theme::text_dim());
    painter.galley(
        pos2(x - count.size().x, title_y - count.size().y * 0.5),
        count,
        theme::text_dim(),
    );
}

fn first_item_time(app: &BunneryApp) -> i64 {
    match app.tab {
        Tab::Gallery => app.gallery_items.first().map(|item| item_time(app, *item)),
        Tab::Favorites => app.favorite_items.first().map(|item| item_time(app, *item)),
        Tab::Albums => app.album_items.first().map(|item| item_time(app, *item)),
        _ => app
            .filtered
            .first()
            .map(|&index| app.photos[index].timeline_time())
            .or_else(|| {
                app.filtered_videos
                    .first()
                    .map(|&index| app.videos[index].timeline_time())
            }),
    }
    .unwrap_or(0)
}

fn item_time(app: &BunneryApp, item: FavoriteItem) -> i64 {
    match item {
        FavoriteItem::Photo(index) => app.photos[index].timeline_time(),
        FavoriteItem::Video(index) => app.videos[index].timeline_time(),
    }
}

/// Cut text with an ellipsis so a date chip stays inside its segment width.
fn truncate_to_width(painter: &Painter, text: &str, font: FontId, max_width: f32) -> String {
    let measure = |value: &str| {
        painter
            .layout_no_wrap(value.to_string(), font.clone(), theme::text())
            .size()
            .x
    };
    if measure(text) <= max_width {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut low = 0usize;
    let mut high = chars.len();
    while low < high {
        let mid = (low + high).div_ceil(2);
        let mut candidate: String = chars[..mid].iter().collect();
        candidate.push('…');
        if measure(&candidate) <= max_width {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let mut fitted: String = chars[..low].iter().collect();
    fitted.push('…');
    fitted
}

fn draw_spinner(painter: &Painter, rect: Rect, time: f64) {
    let center = rect.center();
    let radius = rect.width() * 0.5;
    painter.circle_stroke(center, radius, Stroke::new(2.0, theme::separator()));
    let start = (time * 4.5) as f32;
    let sweep = std::f32::consts::TAU * 0.7;
    let segments = 18;
    let mut points = Vec::with_capacity(segments + 1);
    for k in 0..=segments {
        let angle = start + sweep * (k as f32 / segments as f32);
        points.push(center + Vec2::angled(angle) * radius);
    }
    painter.add(egui::Shape::line(points, Stroke::new(2.0, theme::accent())));
}

fn grid(app: &mut BunneryApp, ctx: &egui::Context, ui: &mut Ui, now_ms: i64) {
    if app.selected_ids.is_empty() {
        app.touch_selection_mode = false;
        app.touch_tile_menu = None;
    }
    if let Some(menu) = app.touch_tile_menu
        && menu
            .popup_id
            .is_some_and(|id| !egui::Popup::is_id_open(ctx, id))
    {
        app.touch_tile_menu = None;
    }
    // Pinch zoom changes the thumbnail size, like the Zoom slider.
    let pointer = ctx.input(|i| i.pointer.latest_pos());
    let pinch = ctx.input(|i| i.zoom_delta());
    let grid_rect = ui.available_rect_before_wrap();
    let over_grid = pointer.is_some_and(|pos| grid_rect.contains(pos));
    if over_grid
        && !app.settings_open
        && !app.view_open
        && !app.filter_open
        && !app.create_open
        && (pinch - 1.0).abs() > 0.001
    {
        let new_size = (app.tile_size * pinch).clamp(96.0, 320.0);
        if (new_size - app.tile_size).abs() > 0.01 {
            app.tile_size = new_size;
            app.view_changed(ctx);
        }
    }
    let width = ui.available_width();
    app.prepare_layout(width, now_ms);
    let layout = app.layout.take().expect("grid layout prepared");

    let primary_pressed = ctx.input(|i| i.pointer.primary_pressed());
    let primary_down = ctx.input(|i| i.pointer.primary_down());
    let primary_released = ctx.input(|i| i.pointer.primary_released());
    if !primary_down && !primary_released {
        // The release can be lost when focus changes mid-gesture.
        app.selection_drag = None;
    }
    let pointer_pos = ctx.input(|i| i.pointer.interact_pos());
    let drag_mods = ctx.input(|i| i.modifiers);
    let now = ctx.input(|i| i.time);
    let touch_press = ctx.input(|i| {
        i.any_touches()
            || i.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Touch {
                        phase: egui::TouchPhase::Start,
                        ..
                    }
                )
            })
    });
    let popup_open = egui::Popup::is_any_open(ctx);
    let can_select = !app.settings_open
        && !app.create_open
        && !app.filter_open
        && !app.view_open
        && app.delete_confirm.is_none();
    let mut cancel_selection_drag = false;
    let mut touch_menu_to_open = None;
    if let Some(drag) = app.selection_drag.as_mut()
        && let Some(pos) = pointer_pos
    {
        if drag.touch {
            match drag.stage {
                SelectionDragStage::Pending => {
                    if drag.start.distance(pos) > 8.0 {
                        // The finger moved before the hold time: this is a scroll,
                        // not a selection drag.
                        cancel_selection_drag = true;
                    } else if primary_down && now - drag.started_at >= TOUCH_SELECT_HOLD {
                        if let Some(tile_id) = drag.context_tile {
                            drag.stage = SelectionDragStage::Menu;
                            drag.current = drag.start;
                            touch_menu_to_open = Some((tile_id, drag.start));
                        } else {
                            drag.stage = SelectionDragStage::Rect;
                            drag.current = pos;
                        }
                    } else if primary_down {
                        let remaining = TOUCH_SELECT_HOLD - (now - drag.started_at);
                        ctx.request_repaint_after(Duration::from_secs_f64(remaining.max(0.0)));
                    }
                }
                SelectionDragStage::Rect => {
                    if primary_down {
                        drag.current = pos;
                    }
                }
                SelectionDragStage::Menu | SelectionDragStage::Dismiss => {}
            }
        } else if primary_down && drag.stage != SelectionDragStage::Dismiss {
            drag.current = pos;
            if drag.stage == SelectionDragStage::Pending && drag.start.distance(pos) > 8.0 {
                drag.stage = SelectionDragStage::Rect;
            }
        }
    }
    if cancel_selection_drag {
        app.selection_drag = None;
    }
    if let Some((tile_id, pos)) = touch_menu_to_open {
        app.select_for_context(tile_id);
        app.touch_tile_menu = Some(TouchTileMenu {
            tile_id,
            pos,
            popup_id: None,
        });
    }
    let touch_selecting = app
        .selection_drag
        .as_ref()
        .is_some_and(|drag| drag.touch && drag.stage == SelectionDragStage::Rect);
    let wheel = ctx.input(|i| i.smooth_scroll_delta.y);

    if app.timeline.generation != app.scroll_generation {
        app.timeline.reset(app.scroll_generation);
    }

    // The built-in scrollbar is hidden; the timeline rail on the right is the
    // scroll bar instead.
    let mut scroll = ScrollArea::vertical()
        .id_salt(("gallery_scroll", app.scroll_generation))
        .auto_shrink([false, false])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
    if touch_selecting {
        scroll = scroll.scroll_source(egui::scroll_area::ScrollSource {
            drag: egui::scroll_area::DragScroll::Never,
            ..Default::default()
        });
    }
    if app.scroll_to_top {
        scroll = scroll.vertical_scroll_offset(0.0);
        app.scroll_to_top = false;
        app.timeline.target = None;
    }
    // The mouse wheel takes over from any smooth scroll in progress.
    if wheel.abs() > 0.05 {
        app.timeline.target = None;
    }
    // Smooth scroll to a target chosen on the timeline rail.
    if let Some(target) = app.timeline.target {
        let current = app.timeline.offset;
        let diff = target - current;
        if diff.abs() <= 0.75 {
            scroll = scroll.vertical_scroll_offset(target.max(0.0));
            app.timeline.target = None;
        } else if diff.abs() > app.timeline.viewport_height.max(1.0) * 1.5 {
            // A jump across many dates goes straight there, so the frames in
            // between do not queue thumbnails the user will never see.
            scroll = scroll.vertical_scroll_offset(target.max(0.0));
            app.timeline.target = None;
        } else {
            let dt = (now - app.timeline.last_frame).clamp(0.001, 0.05) as f32;
            let step = diff * (1.0 - (-dt * 15.0).exp());
            scroll = scroll.vertical_scroll_offset((current + step).max(0.0));
            ctx.request_repaint();
        }
    }
    // Dragging the rail sets the offset directly.
    if let Some(offset) = app.timeline.drag_offset.take() {
        scroll = scroll.vertical_scroll_offset(offset);
    }

    app.visible_cloud.clear();
    app.visible_local.clear();
    let mixed = app.tab == Tab::Gallery
        || app.tab == Tab::Favorites
        || (app.tab == Tab::Albums && app.open_album.is_some());
    let mut tile_hits: Vec<(u64, Rect)> = Vec::new();
    let output = scroll.show_viewport(ui, |ui, viewport| {
        ui.set_min_height(layout.total_height);
        let origin = ui.max_rect().min;

        for row in &layout.rows {
            if row.y + row.h < viewport.min.y - 2.0 || row.y > viewport.max.y + 2.0 {
                continue;
            }
            match &row.kind {
                RowKind::Header { labels } => {
                    let font = theme::bold(13.5);
                    for (index, label) in labels.iter().enumerate() {
                        let next_x = labels
                            .get(index + 1)
                            .map(|next| next.x)
                            .unwrap_or(layout.content_right);
                        let max_chip_w = (next_x - label.x - 4.0).max(0.0);
                        if max_chip_w < 16.0 {
                            continue;
                        }
                        let measure = |text: &str| {
                            ui.painter()
                                .layout_no_wrap(text.to_string(), font.clone(), theme::text())
                                .size()
                                .x
                        };
                        let full_w = measure(&label.text);
                        let short_w = measure(&label.short);
                        let (text, padding) = if full_w + 24.0 <= max_chip_w {
                            (label.text.clone(), 12.0)
                        } else if short_w + 16.0 <= max_chip_w {
                            (label.short.clone(), 8.0)
                        } else {
                            let fitted = truncate_to_width(
                                ui.painter(),
                                &label.short,
                                font.clone(),
                                (max_chip_w - 16.0).max(1.0),
                            );
                            (fitted, 8.0)
                        };
                        let galley = ui
                            .painter()
                            .layout_no_wrap(text, font.clone(), theme::text());
                        let chip_w = (galley.size().x + padding * 2.0).min(max_chip_w);
                        let chip = Rect::from_min_size(
                            origin + vec2(label.x, row.y + (HEADER_H - 28.0) * 0.5),
                            vec2(chip_w.max(16.0), 28.0),
                        );
                        ui.painter()
                            .rect_filled(chip, CornerRadius::same(14), theme::bg_chip());
                        ui.painter().galley(
                            pos2(
                                chip.left() + padding,
                                chip.center().y - galley.size().y * 0.5,
                            ),
                            galley,
                            theme::text(),
                        );
                    }
                }
                RowKind::Tiles { start, end } => {
                    for &divider_x in &row.dividers {
                        let x = origin.x + divider_x;
                        let top = origin.y + row.y;
                        let bottom = top + row.h - GAP;
                        ui.painter().line_segment(
                            [pos2(x, top), pos2(x, bottom)],
                            Stroke::new(1.0, theme::separator()),
                        );
                    }
                    for fi in *start..*end {
                        let (rx, ry, rw, rh) = layout.rects[fi];
                        let rect = Rect::from_min_size(origin + vec2(rx, ry), vec2(rw, rh));
                        let item = if mixed {
                            match app.tab {
                                Tab::Gallery => app.gallery_items.get(fi).copied(),
                                Tab::Favorites => app.favorite_items.get(fi).copied(),
                                _ => app.album_items.get(fi).copied(),
                            }
                        } else {
                            None
                        };
                        if let Some(item) = item {
                            match item {
                                FavoriteItem::Photo(photo_index) => {
                                    tile_hits.push((app.photos[photo_index].id(), rect));
                                    tile(app, ctx, ui, rect, photo_index);
                                }
                                FavoriteItem::Video(video_index) => {
                                    tile_hits.push((app.videos[video_index].id(), rect));
                                    if app.tab == Tab::Favorites {
                                        favorite_video_tile(app, ctx, ui, rect, video_index)
                                    } else {
                                        album_video_tile(app, ctx, ui, rect, video_index)
                                    }
                                }
                            }
                        } else {
                            let photo_index = app.filtered[fi];
                            tile_hits.push((app.photos[photo_index].id(), rect));
                            tile(app, ctx, ui, rect, photo_index);
                        }
                    }
                }
            }
        }
    });

    if primary_pressed
        && let Some(pos) = pointer_pos
        && grid_rect.contains(pos)
        && pos.x < grid_rect.right() - 76.0
        && (popup_open
            || (can_select
                && (touch_press
                    || !tile_hits
                        .iter()
                        .any(|(_, tile_rect)| tile_rect.contains(pos)))))
    {
        let pressed_tile = tile_hits
            .iter()
            .find(|(_, tile_rect)| tile_rect.contains(pos))
            .map(|(tile_id, _)| *tile_id);
        app.selection_drag = Some(SelectionDrag {
            start: pos,
            current: pos,
            stage: if popup_open {
                SelectionDragStage::Dismiss
            } else {
                SelectionDragStage::Pending
            },
            additive: drag_mods.alt || drag_mods.command || app.touch_selection_mode,
            touch: touch_press,
            started_at: now,
            context_tile: if touch_press && !popup_open {
                pressed_tile.filter(|id| app.selected_ids.contains(id))
            } else {
                None
            },
        });
        if touch_press && !popup_open {
            ctx.request_repaint_after(Duration::from_secs_f64(TOUCH_SELECT_HOLD));
        }
    }
    if let Some(drag) = app
        .selection_drag
        .filter(|drag| drag.stage == SelectionDragStage::Rect)
    {
        let rect = Rect::from_two_pos(drag.start, drag.current);
        let accent = theme::accent();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("gallery_selection_box"),
        ));
        painter.rect_filled(
            rect,
            0.0,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 24),
        );
        painter.rect_stroke(rect, 0.0, Stroke::new(1.5, accent), StrokeKind::Inside);
    }
    if primary_released && let Some(drag) = app.selection_drag.take() {
        match drag.stage {
            SelectionDragStage::Menu | SelectionDragStage::Dismiss => {}
            SelectionDragStage::Rect => {
                let rect = Rect::from_two_pos(drag.start, drag.current);
                if !drag.additive {
                    app.selected_ids.clear();
                }
                let mut last = None;
                for (id, tile_rect) in &tile_hits {
                    if tile_rect.intersects(rect) {
                        app.selected_ids.insert(*id);
                        last = Some(*id);
                    }
                }
                if let Some(id) = last {
                    app.selection_anchor = Some(id);
                } else if !drag.additive {
                    app.selection_anchor = None;
                }
                if drag.touch {
                    app.touch_selection_mode = !app.selected_ids.is_empty();
                }
            }
            SelectionDragStage::Pending => {
                if let Some(pos) = pointer_pos
                    && !tile_hits
                        .iter()
                        .any(|(_, tile_rect)| tile_rect.contains(pos))
                {
                    app.clear_selection();
                }
            }
        }
    }

    // Cloud downloads and local thumbnails are only kept for photos that are in view.
    app.thumbs.set_wanted_cloud(&app.visible_cloud);
    app.thumbs.set_wanted_local(&app.visible_local);

    let area = output.inner_rect;
    let content_height = output.content_size.y.max(layout.total_height);
    let offset = output.state.clamped_offset().y;
    crate::ui::timeline::show(
        &mut app.timeline,
        ui,
        area,
        content_height,
        offset,
        &layout.year_marks,
        &layout.day_marks,
        wheel,
    );

    app.layout = Some(layout);
}

fn tile(app: &mut BunneryApp, ctx: &egui::Context, ui: &mut Ui, rect: Rect, photo_index: usize) {
    let id = app.photos[photo_index].id();
    let provider = cloud::provider_for(&app.photos[photo_index].path);
    let group_provider = app.duplicate_provider_for_key(&app.photos[photo_index].key());
    let library_marker = app.library_marker(&app.photos[photo_index].path);
    let cloud_only = app.thumb_cloud.contains(&id);
    let cloud_failed = app.thumb_cloud_failed.contains(&id);
    let selected = app.selected_ids.contains(&id);

    let response = ui.interact(
        rect,
        egui::Id::unique(("tile", id)),
        Sense::click_and_drag(),
    );
    let hovered = response.hovered();
    let radius = CornerRadius::same(12);
    ui.painter().rect_filled(
        rect,
        radius,
        if hovered || selected {
            theme::bg_tile_hover()
        } else {
            theme::bg_tile()
        },
    );

    {
        let photo = &app.photos[photo_index];
        let bucket = crate::thumbs::bucket_for_size(
            rect.width().max(rect.height()) * ctx.pixels_per_point(),
        );
        let texture_info = app.thumb_textures.get_mut(&id).map(|entry| {
            entry.last_used = app.frame;
            (entry.texture.id(), entry.texture.resolution(), entry.bucket)
        });
        if let Some((texture_id, texture_size, texture_bucket)) = texture_info {
            paint_cover(ui, texture_id, texture_size, rect, radius);
            if texture_bucket != bucket {
                if cloud_only {
                    app.thumbs.request_cloud(
                        id,
                        &photo.path,
                        photo.date_modified,
                        photo.size,
                        bucket,
                    );
                } else {
                    app.visible_local.insert((id, bucket));
                    app.thumbs
                        .request(id, &photo.path, photo.date_modified, photo.size, bucket);
                }
            }
            if hovered {
                ui.painter()
                    .rect_filled(rect, radius, Color32::from_white_alpha(16));
                ui.painter().rect_stroke(
                    rect,
                    radius,
                    Stroke::new(1.5, Color32::from_white_alpha(70)),
                    StrokeKind::Inside,
                );
            }
            draw_source_badges(ui.painter(), rect, provider, library_marker, group_provider);
        } else if cloud_only {
            // Cloud photos in view download automatically, after local photos.
            draw_cloud_placeholder(
                ui.painter(),
                rect,
                provider,
                if cloud_failed {
                    "Download failed"
                } else {
                    "Downloading…"
                },
            );
            if !cloud_failed {
                app.visible_cloud.insert(id);
                app.thumbs
                    .request_cloud(id, &photo.path, photo.date_modified, photo.size, bucket);
            }
        } else if app.thumb_failed.contains(&id) {
            let r = Rect::from_center_size(rect.center(), Vec2::splat(rect.width() * 0.32));
            icons::photos(ui.painter(), r, theme::text_dim().gamma_multiply(0.55));
            draw_source_badges(ui.painter(), rect, provider, library_marker, group_provider);
        } else {
            app.visible_local.insert((id, bucket));
            app.thumbs
                .request(id, &photo.path, photo.date_modified, photo.size, bucket);
            draw_source_badges(ui.painter(), rect, provider, library_marker, group_provider);
        }
    }

    draw_selection_overlay(ui.painter(), rect, radius, selected);
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    show_tile_context_menu(app, ctx, &response, id, TileTarget::Photo(photo_index));
    handle_tile_drag(app, ctx, &response, id);
    if response.clicked()
        && !app
            .selection_drag
            .as_ref()
            .is_some_and(SelectionDrag::blocks_click)
    {
        handle_tile_click(app, ctx, TileTarget::Photo(photo_index));
    } else if hovered {
        let photo = &app.photos[photo_index];
        let mut tip = format!(
            "{}\n{}",
            photo.file_name(),
            util::full_datetime_label(photo.timeline_time())
        );
        if photo.width > 0 && photo.height > 0 {
            tip.push_str(&format!("  ·  {} × {}", photo.width, photo.height));
        }
        match provider {
            Some(provider) if cloud_only && cloud_failed => tip.push_str(&format!(
                "\n{} · Download failed. Click to try again.",
                provider.label()
            )),
            Some(provider) if cloud_only => {
                tip.push_str(&format!("\n{} · Downloading…", provider.label()))
            }
            Some(provider) => tip.push_str(&format!("\nStored in {}", provider.label())),
            None => {}
        }
        if let Some(group_provider) = group_provider {
            tip.push_str(&format!("\n{}", grouped_hover_text(group_provider)));
        }
        if let Some(kind) = library_marker {
            tip.push_str(&format!("\nLibrary: {}", kind.label()));
        }
        let _ = response.on_hover_text(tip);
    }
}

/// Square tile for a favorite video in the Favorites tab.
fn favorite_video_tile(
    app: &mut BunneryApp,
    ctx: &egui::Context,
    ui: &mut Ui,
    rect: Rect,
    video_index: usize,
) {
    let video = app.videos[video_index].clone();
    let id = video.id();
    let provider = cloud::provider_for(&video.path);
    let group_provider = app.duplicate_provider_for_key(&video.key());
    let library_marker = app.library_marker(&video.path);
    let selected = app.selected_ids.contains(&id);
    let response = ui.interact(
        rect,
        egui::Id::unique(("favorite_video", id)),
        Sense::click_and_drag(),
    );
    let hovered = response.hovered();
    let radius = CornerRadius::same(12);
    ui.painter().rect_filled(
        rect,
        radius,
        if hovered || selected {
            theme::bg_tile_hover()
        } else {
            theme::bg_tile()
        },
    );
    if paint_video_thumb(app, ctx, ui, rect, &video, radius) {
        draw_play_badge(ui.painter(), rect);
    } else {
        icons::film(
            ui.painter(),
            Rect::from_center_size(
                rect.center() - Vec2::new(0.0, rect.height() * 0.08),
                Vec2::splat(rect.width() * 0.28),
            ),
            theme::text_dim(),
        );
    }
    if hovered {
        ui.painter().rect_stroke(
            rect,
            radius,
            Stroke::new(1.5, Color32::from_white_alpha(70)),
            StrokeKind::Inside,
        );
    }
    draw_source_badges(ui.painter(), rect, provider, library_marker, group_provider);
    draw_selection_overlay(ui.painter(), rect, radius, selected);
    // Caption strip at the bottom with the file name and date.
    let caption = Rect::from_min_max(
        pos2(rect.left() + 8.0, rect.bottom() - 46.0),
        pos2(rect.right() - 8.0, rect.bottom() - 6.0),
    );
    ui.painter().rect_filled(
        caption,
        CornerRadius::same(8),
        Color32::from_black_alpha(110),
    );
    let text_clip = caption.shrink2(vec2(6.0, 2.0));
    let text_painter = ui.painter().with_clip_rect(text_clip);
    text_painter.text(
        pos2(text_clip.left(), caption.center().y - 8.0),
        Align2::LEFT_CENTER,
        video.file_name(),
        FontId::proportional(12.0),
        theme::overlay_text(),
    );
    text_painter.text(
        pos2(text_clip.left(), caption.center().y + 8.0),
        Align2::LEFT_CENTER,
        format!("Video  ·  {}", util::date_label(video.timeline_time())),
        FontId::proportional(10.5),
        theme::overlay_text_dim(),
    );
    // Gold star in the top-right corner removes the video from favorites.
    let star_rect = Rect::from_center_size(
        pos2(rect.right() - 20.0, rect.top() + 20.0),
        Vec2::splat(28.0),
    );
    let star = icons::round_button(
        ui,
        star_rect,
        ("favorite_video_star", id),
        0,
        28,
        |p, r, _| {
            icons::star(p, r.shrink(6.0), theme::favorite_color(), true);
        },
    );
    if star.on_hover_text("Remove from favorites").clicked() {
        app.toggle_video_favorite(video_index);
        return;
    }
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    show_tile_context_menu(app, ctx, &response, id, TileTarget::Video(video_index));
    handle_tile_drag(app, ctx, &response, id);
    if response.clicked()
        && !app
            .selection_drag
            .as_ref()
            .is_some_and(SelectionDrag::blocks_click)
    {
        handle_tile_click(app, ctx, TileTarget::Video(video_index));
    } else if hovered {
        let mut tip = format!(
            "{}\n{}\nVideo  ·  {}",
            video.file_name(),
            util::full_datetime_label(video.timeline_time()),
            util::format_bytes(video.size)
        );
        if let Some(provider) = provider {
            tip.push_str(&format!("\nStored in {}", provider.label()));
        }
        if let Some(group_provider) = group_provider {
            tip.push_str(&format!("\n{}", grouped_hover_text(group_provider)));
        }
        if let Some(kind) = library_marker {
            tip.push_str(&format!("\nLibrary: {}", kind.label()));
        }
        tip.push_str("\nClick to play in Bunnery. Click the star to remove it from Favorites.");
        let _ = response.on_hover_text(tip);
    }
}

/// Square tile for a video shown inside an open album or the Gallery.
fn album_video_tile(
    app: &mut BunneryApp,
    ctx: &egui::Context,
    ui: &mut Ui,
    rect: Rect,
    video_index: usize,
) {
    let video = app.videos[video_index].clone();
    let id = video.id();
    let provider = cloud::provider_for(&video.path);
    let group_provider = app.duplicate_provider_for_key(&video.key());
    let library_marker = app.library_marker(&video.path);
    let selected = app.selected_ids.contains(&id);
    let response = ui.interact(
        rect,
        egui::Id::unique(("album_video", id)),
        Sense::click_and_drag(),
    );
    let hovered = response.hovered();
    let radius = CornerRadius::same(12);
    ui.painter().rect_filled(
        rect,
        radius,
        if hovered || selected {
            theme::bg_tile_hover()
        } else {
            theme::bg_tile()
        },
    );
    if paint_video_thumb(app, ctx, ui, rect, &video, radius) {
        draw_play_badge(ui.painter(), rect);
    } else {
        icons::film(
            ui.painter(),
            Rect::from_center_size(
                rect.center() - Vec2::new(0.0, rect.height() * 0.06),
                Vec2::splat(rect.width() * 0.28),
            ),
            theme::text_dim(),
        );
    }
    if hovered {
        ui.painter().rect_stroke(
            rect,
            radius,
            Stroke::new(1.5, Color32::from_white_alpha(70)),
            StrokeKind::Inside,
        );
    }
    draw_source_badges(ui.painter(), rect, provider, library_marker, group_provider);
    draw_selection_overlay(ui.painter(), rect, radius, selected);
    // Caption strip at the bottom with the file name and date.
    let caption = Rect::from_min_max(
        pos2(rect.left() + 8.0, rect.bottom() - 46.0),
        pos2(rect.right() - 8.0, rect.bottom() - 6.0),
    );
    ui.painter().rect_filled(
        caption,
        CornerRadius::same(8),
        Color32::from_black_alpha(110),
    );
    let text_clip = caption.shrink2(vec2(6.0, 2.0));
    let text_painter = ui.painter().with_clip_rect(text_clip);
    text_painter.text(
        pos2(text_clip.left(), caption.center().y - 8.0),
        Align2::LEFT_CENTER,
        video.file_name(),
        FontId::proportional(12.0),
        theme::overlay_text(),
    );
    text_painter.text(
        pos2(text_clip.left(), caption.center().y + 8.0),
        Align2::LEFT_CENTER,
        format!("Video  ·  {}", util::date_label(video.timeline_time())),
        FontId::proportional(10.5),
        theme::overlay_text_dim(),
    );
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    show_tile_context_menu(app, ctx, &response, id, TileTarget::Video(video_index));
    handle_tile_drag(app, ctx, &response, id);
    if response.clicked()
        && !app
            .selection_drag
            .as_ref()
            .is_some_and(SelectionDrag::blocks_click)
    {
        handle_tile_click(app, ctx, TileTarget::Video(video_index));
    } else if hovered {
        let mut tip = format!(
            "{}\n{}\nVideo  ·  {}",
            video.file_name(),
            util::full_datetime_label(video.timeline_time()),
            util::format_bytes(video.size)
        );
        if let Some(provider) = provider {
            tip.push_str(&format!("\nStored in {}", provider.label()));
        }
        if let Some(group_provider) = group_provider {
            tip.push_str(&format!("\n{}", grouped_hover_text(group_provider)));
        }
        if let Some(kind) = library_marker {
            tip.push_str(&format!("\nLibrary: {}", kind.label()));
        }
        tip.push_str("\nClick to play in Bunnery.");
        let _ = response.on_hover_text(tip);
    }
}

/// Draw the video's thumbnail when it is ready, or request it. Returns true
/// when a thumbnail was drawn; false means show the film icon placeholder.
fn paint_video_thumb(
    app: &mut BunneryApp,
    ctx: &egui::Context,
    ui: &mut Ui,
    rect: Rect,
    video: &Photo,
    radius: CornerRadius,
) -> bool {
    // Lists draw every row; only visible rows should ask for thumbnails.
    if !ui.clip_rect().intersects(rect) {
        return false;
    }
    let id = video.id();
    let provider = cloud::provider_for(&video.path);
    let cloud_only = app.thumb_cloud.contains(&id);
    let cloud_failed = app.thumb_cloud_failed.contains(&id);
    let bucket =
        crate::thumbs::bucket_for_size(rect.width().max(rect.height()) * ctx.pixels_per_point());
    let texture_info = app.thumb_textures.get_mut(&id).map(|entry| {
        entry.last_used = app.frame;
        (entry.texture.id(), entry.texture.resolution(), entry.bucket)
    });
    if let Some((texture_id, texture_size, texture_bucket)) = texture_info {
        paint_cover(ui, texture_id, texture_size, rect, radius);
        if texture_bucket != bucket {
            app.visible_local.insert((id, bucket));
            app.thumbs
                .request(id, &video.path, video.date_modified, video.size, bucket);
        }
        true
    } else if cloud_only && !app.thumb_failed.contains(&id) {
        // Cloud videos in view download automatically, after local photos.
        draw_cloud_placeholder(
            ui.painter(),
            rect,
            provider,
            if cloud_failed {
                "Download failed"
            } else {
                "Downloading…"
            },
        );
        if !cloud_failed {
            app.visible_cloud.insert(id);
            app.thumbs
                .request_cloud(id, &video.path, video.date_modified, video.size, bucket);
        }
        true
    } else {
        if !app.thumb_failed.contains(&id) {
            app.visible_local.insert((id, bucket));
            app.thumbs
                .request(id, &video.path, video.date_modified, video.size, bucket);
        }
        false
    }
}

/// Small play symbol over a video thumbnail.
fn draw_play_badge(painter: &Painter, rect: Rect) {
    let radius = (rect.width().min(rect.height()) * 0.10).clamp(13.0, 22.0);
    let center = rect.center();
    painter.circle_filled(center, radius, Color32::from_black_alpha(150));
    let r = radius * 0.50;
    let tri = vec![
        pos2(center.x - r * 0.55, center.y - r),
        pos2(center.x + r * 0.85, center.y),
        pos2(center.x - r * 0.55, center.y + r),
    ];
    painter.add(egui::Shape::convex_polygon(
        tri,
        Color32::WHITE,
        Stroke::NONE,
    ));
}

/// Draw a square thumbnail in any tile shape without stretching it: the image
/// is cropped at the center to cover the whole tile.
fn paint_cover(
    ui: &mut Ui,
    texture_id: egui::TextureId,
    texture_size: [usize; 2],
    rect: Rect,
    radius: CornerRadius,
) {
    let tex_w = texture_size[0].max(1) as f32;
    let tex_h = texture_size[1].max(1) as f32;
    let tex_aspect = tex_w / tex_h;
    let rect_aspect = rect.width() / rect.height().max(1.0);
    let uv = if rect_aspect > tex_aspect {
        let h = (tex_aspect / rect_aspect).max(0.05);
        let pad = (1.0 - h) * 0.5;
        Rect::from_min_max(pos2(0.0, pad), pos2(1.0, 1.0 - pad))
    } else {
        let w = (rect_aspect / tex_aspect).max(0.05);
        let pad = (1.0 - w) * 0.5;
        Rect::from_min_max(pos2(pad, 0.0), pos2(1.0 - pad, 1.0))
    };
    let image = egui::Image::new(egui::load::SizedTexture::new(texture_id, rect.size()))
        .uv(uv)
        .fit_to_exact_size(rect.size())
        .corner_radius(radius);
    image.paint_at(ui, rect);
}

fn grouped_hover_text(provider: CloudProvider) -> String {
    let cloud = if provider == CloudProvider::Other {
        "a cloud copy".to_string()
    } else {
        format!("a {} copy", provider.label())
    };
    format!("Grouped with {cloud}. Actions use the local file.")
}

fn draw_source_badges(
    painter: &Painter,
    tile: Rect,
    provider: Option<CloudProvider>,
    library: Option<crate::library::LibraryKind>,
    grouped_cloud: Option<CloudProvider>,
) {
    let mut y = 0.0;
    if let Some(provider) = grouped_cloud {
        draw_grouped_badge(painter, tile, provider);
        y = 26.0;
    } else if let Some(provider) = provider {
        draw_cloud_badge(painter, tile, provider);
        y = 26.0;
    }
    if let Some(kind) = library {
        draw_library_badge(painter, tile, kind, y);
    }
}

/// Badge for a local file that also exists in the cloud.
fn draw_grouped_badge(painter: &Painter, tile: Rect, provider: CloudProvider) {
    let galley = painter.layout_no_wrap(
        "Cloud+Local".to_string(),
        FontId::proportional(10.0),
        theme::overlay_text(),
    );
    let height = 20.0;
    let width = 20.0 + galley.size().x + 6.0;
    let badge = Rect::from_min_size(tile.min + vec2(6.0, 6.0), vec2(width, height));
    painter.rect_filled(
        badge,
        CornerRadius::same(10),
        Color32::from_black_alpha(165),
    );
    icons::cloud(
        painter,
        Rect::from_center_size(
            pos2(badge.left() + 11.0, badge.center().y),
            Vec2::splat(11.0),
        ),
        theme::cloud_color(provider),
    );
    painter.galley(
        pos2(
            badge.left() + 20.0,
            badge.center().y - galley.size().y * 0.5,
        ),
        galley,
        theme::overlay_text(),
    );
}

fn draw_library_badge(
    painter: &Painter,
    tile: Rect,
    kind: crate::library::LibraryKind,
    offset_y: f32,
) {
    let galley = painter.layout_no_wrap(
        kind.label().to_string(),
        FontId::proportional(10.5),
        theme::overlay_text(),
    );
    let height = 20.0;
    let width = 22.0 + galley.size().x + 7.0;
    let badge = Rect::from_min_size(tile.min + vec2(6.0, 6.0 + offset_y), vec2(width, height));
    painter.rect_filled(
        badge,
        CornerRadius::same(10),
        Color32::from_black_alpha(150),
    );
    let icon_rect = Rect::from_center_size(
        pos2(badge.left() + 12.0, badge.center().y),
        Vec2::splat(12.0),
    );
    let color = match kind {
        crate::library::LibraryKind::External => Color32::from_rgb(255, 185, 71),
        crate::library::LibraryKind::Network => Color32::from_rgb(167, 139, 250),
        crate::library::LibraryKind::Local => theme::overlay_text_dim(),
    };
    match kind {
        crate::library::LibraryKind::External => {
            icons::external_drive(painter, icon_rect, color);
        }
        crate::library::LibraryKind::Network => {
            icons::network(painter, icon_rect, color);
        }
        crate::library::LibraryKind::Local => {}
    }
    painter.galley(
        pos2(
            badge.left() + 22.0,
            badge.center().y - galley.size().y * 0.5,
        ),
        galley,
        theme::overlay_text(),
    );
}

fn draw_cloud_badge(painter: &Painter, tile: Rect, provider: CloudProvider) {
    let galley = painter.layout_no_wrap(
        provider.label().to_string(),
        FontId::proportional(10.5),
        theme::overlay_text(),
    );
    let height = 20.0;
    let width = 22.0 + galley.size().x + 7.0;
    let badge = Rect::from_min_size(tile.min + vec2(6.0, 6.0), vec2(width, height));
    painter.rect_filled(
        badge,
        CornerRadius::same(10),
        Color32::from_black_alpha(150),
    );
    icons::cloud(
        painter,
        Rect::from_center_size(
            pos2(badge.left() + 12.0, badge.center().y),
            Vec2::splat(12.0),
        ),
        theme::cloud_color(provider),
    );
    painter.galley(
        pos2(
            badge.left() + 22.0,
            badge.center().y - galley.size().y * 0.5,
        ),
        galley,
        theme::overlay_text(),
    );
}

fn draw_cloud_placeholder(
    painter: &Painter,
    rect: Rect,
    provider: Option<CloudProvider>,
    status: &str,
) {
    let provider = provider.unwrap_or(CloudProvider::Other);
    let cx = rect.center().x;
    let cy = rect.center().y;
    let icon_size = (rect.width() * 0.34).clamp(32.0, 60.0);
    icons::cloud(
        painter,
        Rect::from_center_size(pos2(cx, cy - 22.0), Vec2::splat(icon_size)),
        theme::cloud_color(provider),
    );
    painter.text(
        pos2(cx, cy + 16.0),
        Align2::CENTER_CENTER,
        provider.label(),
        theme::bold(13.0),
        theme::text(),
    );
    painter.text(
        pos2(cx, cy + 34.0),
        Align2::CENTER_CENTER,
        status,
        FontId::proportional(11.5),
        theme::text_dim(),
    );
}

fn albums_view(app: &mut BunneryApp, ctx: &egui::Context, ui: &mut Ui) {
    app.visible_cloud.clear();
    app.visible_local.clear();
    let query = app.query.trim().to_lowercase();
    let list: Vec<AlbumInfo> = app
        .albums
        .iter()
        .filter(|a| query.is_empty() || a.name.to_lowercase().contains(&query))
        .map(|a| AlbumInfo {
            key: a.key.clone(),
            name: a.name.clone(),
            count: a.count,
            cover: a.cover,
        })
        .collect();
    if list.is_empty() {
        let rect = ui.available_rect_before_wrap();
        let center = rect.center();
        let painter = ui.painter();
        icons::album(
            painter,
            Rect::from_center_size(center - Vec2::new(0.0, 40.0), Vec2::splat(54.0)),
            theme::text_dim().gamma_multiply(0.6),
        );
        painter.text(
            center + Vec2::new(0.0, 18.0),
            Align2::CENTER_CENTER,
            if query.is_empty() {
                "No albums yet"
            } else {
                "No albums match your search"
            },
            theme::bold(18.0),
            theme::text(),
        );
        painter.text(
            center + Vec2::new(0.0, 44.0),
            Align2::CENTER_CENTER,
            "Albums are made from the folders in your Pictures folder.",
            FontId::proportional(13.0),
            theme::text_dim(),
        );
        return;
    }

    egui::ScrollArea::vertical()
        .id_salt("albums_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let width = (ui.available_width() - PAD_X - PAD_RIGHT).max(1.0);
            let gap = 16.0;
            let target = 210.0;
            let cols = (((width + gap) / (target + gap)).floor() as usize).max(1);
            let card_w = ((width - gap * (cols as f32 - 1.0)) / cols as f32)
                .floor()
                .max(120.0);
            let cover = card_w;
            let row_h = cover + 54.0;
            let rows = list.len().div_ceil(cols);
            ui.add_space(6.0);
            let origin = ui.cursor().min + vec2(PAD_X, 0.0);
            let (_, _) = ui.allocate_exact_size(
                vec2(ui.available_width(), rows as f32 * row_h + 24.0),
                Sense::hover(),
            );
            for (i, album) in list.iter().enumerate() {
                let col = i % cols;
                let row = i / cols;
                let pos = origin + vec2(col as f32 * (card_w + gap), row as f32 * row_h);
                let cover_rect = Rect::from_min_size(pos, Vec2::splat(cover));
                let card_rect = Rect::from_min_size(pos, vec2(card_w, row_h - 6.0));
                let response = ui.interact(
                    card_rect,
                    egui::Id::unique(("album", &album.key)),
                    Sense::click(),
                );
                let hovered = response.hovered();
                let radius = CornerRadius::same(12);
                ui.painter().rect_filled(
                    cover_rect,
                    radius,
                    if hovered {
                        theme::bg_tile_hover()
                    } else {
                        theme::bg_tile()
                    },
                );
                match album.cover {
                    AlbumCover::Photo(cover_index) => {
                        let photo = &app.photos[cover_index];
                        let id = photo.id();
                        let cover_bucket =
                            crate::thumbs::bucket_for_size(cover * ctx.pixels_per_point());
                        let cover_tex = app.thumb_textures.get_mut(&id).map(|entry| {
                            entry.last_used = app.frame;
                            (entry.texture.id(), entry.texture.resolution(), entry.bucket)
                        });
                        if let Some((texture_id, texture_size, texture_bucket)) = cover_tex {
                            paint_cover(ui, texture_id, texture_size, cover_rect, radius);
                            if texture_bucket != cover_bucket {
                                app.visible_local.insert((id, cover_bucket));
                                app.thumbs.request(
                                    id,
                                    &photo.path,
                                    photo.date_modified,
                                    photo.size,
                                    cover_bucket,
                                );
                            }
                            if hovered {
                                ui.painter().rect_filled(
                                    cover_rect,
                                    radius,
                                    Color32::from_white_alpha(16),
                                );
                            }
                        } else {
                            if !app.thumb_failed.contains(&id) {
                                app.visible_local.insert((id, cover_bucket));
                                app.thumbs.request(
                                    id,
                                    &photo.path,
                                    photo.date_modified,
                                    photo.size,
                                    cover_bucket,
                                );
                            }
                            icons::photos(
                                ui.painter(),
                                Rect::from_center_size(
                                    cover_rect.center(),
                                    Vec2::splat(cover * 0.30),
                                ),
                                theme::text_dim().gamma_multiply(0.5),
                            );
                        }
                    }
                    AlbumCover::Video(video_index) => {
                        let video = app.videos[video_index].clone();
                        if paint_video_thumb(app, ctx, ui, cover_rect, &video, radius) {
                            draw_play_badge(ui.painter(), cover_rect);
                        } else {
                            icons::film(
                                ui.painter(),
                                Rect::from_center_size(
                                    cover_rect.center(),
                                    Vec2::splat(cover * 0.28),
                                ),
                                theme::text_dim(),
                            );
                        }
                        if hovered {
                            ui.painter().rect_filled(
                                cover_rect,
                                radius,
                                Color32::from_white_alpha(16),
                            );
                        }
                    }
                }
                let text_clip =
                    Rect::from_min_max(pos + vec2(0.0, cover + 6.0), pos + vec2(card_w, row_h));
                let text_painter = ui.painter().with_clip_rect(text_clip);
                let name = text_painter.layout_no_wrap(
                    album.name.clone(),
                    theme::bold(14.0),
                    theme::text(),
                );
                text_painter.galley(pos + vec2(2.0, cover + 8.0), name, theme::text());
                text_painter.text(
                    pos + vec2(2.0, cover + 32.0),
                    Align2::LEFT_CENTER,
                    format!(
                        "{} {}",
                        util::format_count(album.count),
                        if album.count == 1 { "item" } else { "items" }
                    ),
                    FontId::proportional(12.0),
                    theme::text_dim(),
                );
                let response = response.on_hover_cursor(CursorIcon::PointingHand);
                if response.clicked() {
                    app.open_album(album.key.clone(), album.name.clone());
                }
            }
        });
    app.thumbs.set_wanted_cloud(&app.visible_cloud);
    app.thumbs.set_wanted_local(&app.visible_local);
    let _ = ctx;
}

fn videos_view(app: &mut BunneryApp, ctx: &egui::Context, ui: &mut Ui) {
    app.visible_cloud.clear();
    app.visible_local.clear();
    if app.filtered_videos.is_empty() {
        let rect = ui.available_rect_before_wrap();
        let center = rect.center();
        let painter = ui.painter();
        icons::film(
            painter,
            Rect::from_center_size(center - Vec2::new(0.0, 40.0), Vec2::splat(54.0)),
            theme::text_dim().gamma_multiply(0.6),
        );
        let (title, subtitle) = if !app.query.trim().is_empty() && !app.videos.is_empty() {
            ("No videos match your search", "Try a file name or a date.")
        } else if app.videos.is_empty() && app.indexing {
            (
                "Looking for videos…",
                "Videos in your Pictures folder appear here.",
            )
        } else {
            (
                "No videos yet",
                "Videos in your Pictures folder appear here.",
            )
        };
        painter.text(
            center + Vec2::new(0.0, 18.0),
            Align2::CENTER_CENTER,
            title,
            theme::bold(18.0),
            theme::text(),
        );
        painter.text(
            center + Vec2::new(0.0, 44.0),
            Align2::CENTER_CENTER,
            subtitle,
            FontId::proportional(13.0),
            theme::text_dim(),
        );
        return;
    }

    let video_indices = app.filtered_videos.clone();
    egui::ScrollArea::vertical()
        .id_salt("videos_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let width = (ui.available_width() - PAD_X - PAD_RIGHT).max(1.0);
            let gap = 12.0;
            let target = 200.0;
            let cols = (((width + gap) / (target + gap)).floor() as usize).max(1);
            let tile = ((width - gap * (cols as f32 - 1.0)) / cols as f32)
                .floor()
                .max(120.0);
            let row_h = tile + 48.0;
            let rows = app.filtered_videos.len().div_ceil(cols);
            ui.add_space(6.0);
            let origin = ui.cursor().min + vec2(PAD_X, 0.0);
            let (_, _) = ui.allocate_exact_size(
                vec2(ui.available_width(), rows as f32 * row_h + 24.0),
                Sense::hover(),
            );
            for (i, &video_index) in video_indices.iter().enumerate() {
                let video = app.videos[video_index].clone();
                let video_id = video.id();
                let selected = app.selected_ids.contains(&video_id);
                let col = i % cols;
                let row = i / cols;
                let pos = origin + vec2(col as f32 * (tile + gap), row as f32 * row_h);
                let tile_rect = Rect::from_min_size(pos, Vec2::splat(tile));
                let card_rect = Rect::from_min_size(pos, vec2(tile, row_h - 6.0));
                let response = ui.interact(
                    card_rect,
                    egui::Id::unique(("video", video_id)),
                    Sense::click_and_drag(),
                );
                let hovered = response.hovered();
                let radius = CornerRadius::same(12);
                ui.painter().rect_filled(
                    tile_rect,
                    radius,
                    if hovered || selected {
                        theme::bg_tile_hover()
                    } else {
                        theme::bg_tile()
                    },
                );
                if paint_video_thumb(app, ctx, ui, tile_rect, &video, radius) {
                    draw_play_badge(ui.painter(), tile_rect);
                } else {
                    icons::film(
                        ui.painter(),
                        Rect::from_center_size(tile_rect.center(), Vec2::splat(tile * 0.30)),
                        theme::text_dim(),
                    );
                }
                if hovered {
                    ui.painter().rect_stroke(
                        tile_rect,
                        radius,
                        Stroke::new(1.5, Color32::from_white_alpha(70)),
                        StrokeKind::Inside,
                    );
                }
                let group_provider = app.duplicate_provider_for_key(&video.key());
                draw_source_badges(
                    ui.painter(),
                    tile_rect,
                    cloud::provider_for(&video.path),
                    None,
                    group_provider,
                );
                draw_selection_overlay(ui.painter(), tile_rect, radius, selected);
                let favorite = app.rating_of(&video) == crate::rating::Rating::Favorite;
                let star_rect =
                    Rect::from_center_size(pos + vec2(tile - 20.0, 20.0), Vec2::splat(28.0));
                let star = icons::round_button(
                    ui,
                    star_rect,
                    ("video_fav", video.id()),
                    0,
                    28,
                    |p, r, c| {
                        icons::star(
                            p,
                            r.shrink(6.0),
                            if favorite { theme::favorite_color() } else { c },
                            favorite,
                        );
                    },
                );
                let star_clicked = star
                    .on_hover_text(if favorite {
                        "Remove from favorites"
                    } else {
                        "Add to favorites"
                    })
                    .clicked();
                let text_clip =
                    Rect::from_min_max(pos + vec2(0.0, tile + 6.0), pos + vec2(tile, row_h));
                let text_painter = ui.painter().with_clip_rect(text_clip);
                text_painter.text(
                    pos + vec2(2.0, tile + 16.0),
                    Align2::LEFT_CENTER,
                    video.file_name(),
                    FontId::proportional(12.5),
                    theme::text(),
                );
                let meta = format!(
                    "{}  ·  {}",
                    util::date_label(video.timeline_time()),
                    util::format_bytes(video.size)
                );
                text_painter.text(
                    pos + vec2(2.0, tile + 34.0),
                    Align2::LEFT_CENTER,
                    meta,
                    FontId::proportional(11.0),
                    theme::text_dim(),
                );
                let response = response.on_hover_cursor(CursorIcon::PointingHand);
                show_tile_context_menu(
                    app,
                    ctx,
                    &response,
                    video_id,
                    TileTarget::Video(video_index),
                );
                handle_tile_drag(app, ctx, &response, video_id);
                if star_clicked {
                    app.toggle_video_favorite(video_index);
                } else if response.clicked()
                    && !app
                        .selection_drag
                        .as_ref()
                        .is_some_and(SelectionDrag::blocks_click)
                {
                    handle_tile_click(app, ctx, TileTarget::Video(video_index));
                } else if hovered {
                    let mut tip = format!(
                        "{}\n{}",
                        video.file_name(),
                        util::full_datetime_label(video.timeline_time())
                    );
                    tip.push_str(&format!("  ·  {}", util::format_bytes(video.size)));
                    if let Some(provider) = cloud::provider_for(&video.path) {
                        tip.push_str(&format!("\nStored in {}", provider.label()));
                    }
                    if let Some(group_provider) = group_provider {
                        tip.push_str(&format!("\n{}", grouped_hover_text(group_provider)));
                    }
                    tip.push_str(
                        "\nClick to play in Bunnery. Click the star to add or remove Favorites.",
                    );
                    let _ = response.on_hover_text(tip);
                }
            }
        });
    app.thumbs.set_wanted_cloud(&app.visible_cloud);
    app.thumbs.set_wanted_local(&app.visible_local);
    let _ = ctx;
}

fn empty_state(app: &BunneryApp, ctx: &egui::Context, ui: &mut Ui) {
    let rect = ui.available_rect_before_wrap();
    let center = rect.center();
    let painter = ui.painter();

    if (!app.query.trim().is_empty() || app.active_filter_count() > 0) && !app.photos.is_empty() {
        let icon = Rect::from_center_size(center - Vec2::new(0.0, 34.0), Vec2::splat(54.0));
        icons::search(painter, icon, theme::text_dim().gamma_multiply(0.7));
        let mixed_view = app.tab == Tab::Gallery
            || app.tab == Tab::Favorites
            || (app.tab == Tab::Albums && app.open_album.is_some());
        let only_filters = app.query.trim().is_empty();
        let title = if only_filters {
            if mixed_view {
                "No items match your filters"
            } else {
                "No photos match your filters"
            }
        } else if mixed_view {
            "No items match your search"
        } else {
            "No photos match your search"
        };
        painter.text(
            center + Vec2::new(0.0, 22.0),
            Align2::CENTER_CENTER,
            title,
            theme::bold(18.0),
            theme::text(),
        );
        painter.text(
            center + Vec2::new(0.0, 48.0),
            Align2::CENTER_CENTER,
            if only_filters {
                "Change or clear the filters to see more."
            } else {
                "Try a file name or a date, like \"beach\" or \"2024\"."
            },
            FontId::proportional(13.0),
            theme::text_dim(),
        );
    } else if app.photos.is_empty() && app.indexing {
        let icon = Rect::from_center_size(center - Vec2::new(0.0, 72.0), Vec2::splat(52.0));
        icons::photos(painter, icon, theme::accent());
        painter.text(
            center + Vec2::new(0.0, -8.0),
            Align2::CENTER_CENTER,
            "Getting your photos ready",
            theme::bold(20.0),
            theme::text(),
        );
        let subtitle = if app.progress_found > 0 {
            format!(
                "Found {} photos so far…",
                util::format_count(app.progress_found)
            )
        } else {
            "Looking through your Pictures folder…".to_string()
        };
        painter.text(
            center + Vec2::new(0.0, 20.0),
            Align2::CENTER_CENTER,
            subtitle,
            FontId::proportional(14.0),
            theme::text_dim(),
        );
        // Indeterminate progress bar.
        let bar = Rect::from_center_size(center + Vec2::new(0.0, 54.0), Vec2::new(180.0, 4.0));
        painter.rect_filled(bar, CornerRadius::same(2), theme::bg_tile());
        let t = (ui.input(|i| i.time) as f32 * 0.55).fract();
        let segment_width = 56.0;
        let x = bar.left() + (bar.width() - segment_width) * t;
        let segment = Rect::from_min_size(pos2(x, bar.top()), Vec2::new(segment_width, 4.0));
        painter.rect_filled(segment, CornerRadius::same(2), theme::accent());
        ctx.request_repaint();
    } else if app.photos.is_empty() {
        let icon = Rect::from_center_size(center - Vec2::new(0.0, 58.0), Vec2::splat(56.0));
        icons::photos(painter, icon, theme::text_dim().gamma_multiply(0.6));
        painter.text(
            center,
            Align2::CENTER_CENTER,
            "No photos yet",
            theme::bold(20.0),
            theme::text(),
        );
        painter.text(
            center + Vec2::new(0.0, 28.0),
            Align2::CENTER_CENTER,
            "Add photos to your Pictures folder, then press F5 to refresh.",
            FontId::proportional(14.0),
            theme::text_dim(),
        );
    } else {
        // Photos exist, but none in this tab.
        let (title, subtitle) = match app.tab {
            Tab::Favorites => (
                "No favorites yet",
                "Open a photo and click the star, or click the star on a video, to add it here.",
            ),
            Tab::Local => (
                "No local photos",
                "Photos outside cloud folders appear here.",
            ),
            Tab::Cloud => (
                "No cloud photos",
                "Photos in OneDrive, iCloud, Dropbox or Google Drive folders appear here.",
            ),
            Tab::Albums => ("This album is empty", "No photos or videos in this folder."),
            Tab::Videos => (
                "No videos yet",
                "Videos in your Pictures folder appear here.",
            ),
            _ => ("No photos", ""),
        };
        let icon_rect = Rect::from_center_size(center - Vec2::new(0.0, 40.0), Vec2::splat(54.0));
        match app.tab {
            Tab::Favorites => icons::star(
                painter,
                icon_rect,
                theme::text_dim().gamma_multiply(0.7),
                false,
            ),
            Tab::Local => icons::device(painter, icon_rect, theme::text_dim().gamma_multiply(0.7)),
            Tab::Cloud => icons::cloud(painter, icon_rect, theme::text_dim().gamma_multiply(0.7)),
            Tab::Albums => icons::album(painter, icon_rect, theme::text_dim().gamma_multiply(0.7)),
            Tab::Videos => icons::film(painter, icon_rect, theme::text_dim().gamma_multiply(0.7)),
            Tab::Map => icons::map_pin(painter, icon_rect, theme::text_dim().gamma_multiply(0.7)),
            Tab::Gallery => {
                icons::photos(painter, icon_rect, theme::text_dim().gamma_multiply(0.6))
            }
        }
        painter.text(
            center + Vec2::new(0.0, 18.0),
            Align2::CENTER_CENTER,
            title,
            theme::bold(18.0),
            theme::text(),
        );
        painter.text(
            center + Vec2::new(0.0, 44.0),
            Align2::CENTER_CENTER,
            subtitle,
            FontId::proportional(13.0),
            theme::text_dim(),
        );
    }
}

#[derive(Clone, Copy)]
enum TileTarget {
    Photo(usize),
    Video(usize),
}

fn draw_selection_overlay(painter: &Painter, rect: Rect, radius: CornerRadius, selected: bool) {
    if !selected {
        return;
    }
    let accent = theme::accent();
    painter.rect_filled(
        rect,
        radius,
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 36),
    );
    painter.rect_stroke(rect, radius, Stroke::new(2.5, accent), StrokeKind::Inside);
    let center = pos2(rect.left() + 17.0, rect.top() + 17.0);
    painter.circle_filled(center, 11.0, accent);
    painter.line_segment(
        [
            pos2(center.x - 4.5, center.y),
            pos2(center.x - 1.0, center.y + 4.0),
        ],
        Stroke::new(2.0, Color32::WHITE),
    );
    painter.line_segment(
        [
            pos2(center.x - 1.0, center.y + 4.0),
            pos2(center.x + 5.0, center.y - 4.0),
        ],
        Stroke::new(2.0, Color32::WHITE),
    );
}

fn handle_tile_drag(app: &mut BunneryApp, ctx: &egui::Context, response: &egui::Response, id: u64) {
    if !response.drag_started() || ctx.input(|i| i.any_touches()) {
        return;
    }
    if !app.selected_ids.contains(&id) {
        app.selected_ids.clear();
        app.selected_ids.insert(id);
        app.selection_anchor = Some(id);
    }
    app.drag_selected_files(ctx);
}

fn handle_tile_click(app: &mut BunneryApp, ctx: &egui::Context, target: TileTarget) {
    if app
        .selection_drag
        .as_ref()
        .is_some_and(SelectionDrag::blocks_click)
    {
        return;
    }
    let (target, id) = match target {
        TileTarget::Photo(index) => {
            let index = app.canonical_photo_index(index);
            (TileTarget::Photo(index), app.photos[index].id())
        }
        TileTarget::Video(index) => {
            let index = app.canonical_video_index(index);
            (TileTarget::Video(index), app.videos[index].id())
        }
    };
    let touch_click = app.selection_drag.as_ref().is_some_and(|drag| drag.touch)
        || ctx.input(|i| {
            i.any_touches()
                || i.events
                    .iter()
                    .any(|event| matches!(event, egui::Event::Touch { .. }))
        });
    if touch_click && app.touch_selection_mode {
        app.toggle_select(id);
        if app.selected_ids.is_empty() {
            app.clear_selection();
        }
        return;
    }
    if !touch_click {
        app.touch_selection_mode = false;
    }
    let (shift, additive) =
        ctx.input(|i| (i.modifiers.shift, i.modifiers.alt || i.modifiers.command));
    if shift {
        app.select_range(id);
        return;
    }
    if additive {
        app.toggle_select(id);
        return;
    }
    app.selected_ids.clear();
    app.selected_ids.insert(id);
    app.selection_anchor = Some(id);
    match target {
        TileTarget::Photo(index) => app.open_photo_index(ctx, index),
        TileTarget::Video(index) => app.open_video_viewer(ctx, index),
    }
}

fn show_tile_context_menu(
    app: &mut BunneryApp,
    ctx: &egui::Context,
    response: &egui::Response,
    id: u64,
    target: TileTarget,
) {
    if response.secondary_clicked() {
        app.select_for_context(id);
    }
    let popup_id = response.id.with("popup");
    let mut menu_pos = None;
    let mut open_menu = false;
    let mut clear_menu = false;
    if let Some(menu) = app
        .touch_tile_menu
        .as_mut()
        .filter(|menu| menu.tile_id == id)
    {
        match menu.popup_id {
            Some(known) if !egui::Popup::is_id_open(ctx, known) => clear_menu = true,
            Some(_) => menu_pos = Some(menu.pos),
            None => {
                menu.popup_id = Some(popup_id);
                menu_pos = Some(menu.pos);
                open_menu = true;
            }
        }
    }
    if clear_menu {
        app.touch_tile_menu = None;
    }
    let mut popup = egui::Popup::context_menu(response);
    if let Some(pos) = menu_pos {
        popup = popup.at_position(pos);
        // Keep the menu open when the finger lifts after the hold, and let
        // popup click handling close it on the next tap.
        popup = popup.open_memory(open_menu.then_some(egui::SetOpenCommand::Bool(true)));
    }
    let _ = popup.show(|ui| {
        tile_context_menu(app, ctx, ui, target);
    });
}

fn tile_context_menu(app: &mut BunneryApp, ctx: &egui::Context, ui: &mut Ui, target: TileTarget) {
    let all_local_files = app.selection_all_local_files();
    let all_files = app.selection_all_files();
    let all_local = app.selection_all_local();
    if ui.add(egui::Button::new("Open")).clicked() {
        match target {
            TileTarget::Photo(index) => app.open_photo_index(ctx, index),
            TileTarget::Video(index) => app.open_video_viewer(ctx, index),
        }
        ui.close();
        return;
    }
    ui.separator();
    let cut = ui.add_enabled(
        all_local_files,
        egui::Button::new("Cut").shortcut_text("Ctrl+X"),
    );
    if cut.clicked() {
        app.context_copy_selected(ctx, true);
        ui.close();
        return;
    }
    let copy = ui.add_enabled(all_files, egui::Button::new("Copy").shortcut_text("Ctrl+C"));
    if copy.clicked() {
        app.context_copy_selected(ctx, false);
        ui.close();
        return;
    }
    let has_clipboard = crate::file_ops::clipboard_has_files();
    let paste = ui.add_enabled(
        has_clipboard,
        egui::Button::new("Paste").shortcut_text("Ctrl+V"),
    );
    if paste.clicked() {
        app.context_paste(ctx);
        ui.close();
        return;
    }
    if !has_clipboard {
        let _ = paste.on_disabled_hover_text("The clipboard does not contain files.");
    }
    let export = ui.add_enabled(all_local_files, egui::Button::new("Export…"));
    if export.clicked() {
        app.context_export_selected(ctx);
        ui.close();
        return;
    }
    if !all_files {
        let _ = export.on_disabled_hover_text("Available for files stored on this PC.");
    }
    ui.separator();
    if all_local {
        if ui
            .add(egui::Button::new("Delete…").shortcut_text("Del"))
            .clicked()
        {
            app.request_delete_selected(ctx);
            ui.close();
        }
    } else {
        let delete = ui.add_enabled(false, egui::Button::new("Delete…"));
        let _ = delete.on_disabled_hover_text("Delete is available for files stored on this PC.");
    }
}

fn delete_dialog(app: &mut BunneryApp, ctx: &egui::Context) {
    if app.delete_confirm.is_none() {
        return;
    }
    let mut confirm: Option<bool> = None;
    let mut cancel = false;
    let frame = egui::Frame::NONE
        .fill(theme::floating_fill())
        .stroke(Stroke::new(1.0, theme::separator()))
        .corner_radius(CornerRadius::same(theme::PANEL_RADIUS))
        .inner_margin(egui::Margin::same(20));
    let response = egui::Modal::new(egui::Id::unique("delete_items_modal"))
        .frame(frame)
        .show(ctx, |ui| {
            let Some(state) = app.delete_confirm.as_mut() else {
                return;
            };
            ui.set_width(430.0);
            let count = state.photos.len();
            ui.label(
                RichText::new(if count == 1 {
                    "Remove this item?"
                } else {
                    "Remove these items?"
                })
                .font(theme::bold(18.0))
                .color(theme::text()),
            );
            ui.add_space(8.0);
            let mut names: Vec<String> = state
                .photos
                .iter()
                .take(3)
                .map(|photo| photo.file_name().into_owned())
                .collect();
            if count > 3 {
                names.push(format!("and {} more", count - 3));
            }
            ui.label(
                RichText::new(names.join("\n"))
                    .color(theme::text_dim())
                    .size(12.5),
            );
            ui.add_space(12.0);
            ui.checkbox(&mut state.delete_from_disk, "Move to Recycle Bin");
            ui.add_space(6.0);
            if state.delete_from_disk {
                ui.label(
                    RichText::new(format!(
                        "{count} {} moved to the Recycle Bin. You can restore {} from there.",
                        if count == 1 {
                            "file will be"
                        } else {
                            "files will be"
                        },
                        if count == 1 { "it" } else { "them" }
                    ))
                    .color(theme::text_dim())
                    .size(12.0),
                );
            } else {
                ui.label(
                    RichText::new(
                        "The files stay on disk. They are removed from the gallery only.",
                    )
                    .color(theme::text_dim())
                    .size(12.0),
                );
            }
            ui.add_space(16.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if state.delete_from_disk {
                    "Move to Recycle Bin"
                } else {
                    "Remove from gallery"
                };
                let button =
                    egui::Button::new(RichText::new(label).color(if state.delete_from_disk {
                        Color32::WHITE
                    } else {
                        theme::text()
                    }))
                    .min_size(Vec2::new(140.0, 32.0));
                let button = if state.delete_from_disk {
                    button.fill(theme::status_error())
                } else {
                    button
                };
                if ui.add(button).clicked() {
                    confirm = Some(state.delete_from_disk);
                }
                if ui
                    .add(egui::Button::new("Cancel").min_size(Vec2::new(84.0, 32.0)))
                    .clicked()
                {
                    cancel = true;
                }
            });
        });
    if response.should_close() {
        cancel = true;
    }
    if let Some(delete_from_disk) = confirm {
        app.confirm_delete_selected(ctx, delete_from_disk);
    } else if cancel {
        app.delete_confirm = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn river_rows_fill_width_with_larger_portraits() {
        let now = chrono::Local::now().timestamp_millis();
        let times = vec![now; 5];
        let aspects = vec![0.667, 1.5, 1.0, 0.75, 1.333];
        let width = 1000.0;
        let layout =
            GridLayout::compute_times(&times, &aspects, width, now, 200.0, ViewMode::River);
        let row = layout
            .rows
            .iter()
            .find_map(|row| match &row.kind {
                RowKind::Tiles { start, end } => Some((*start, *end)),
                _ => None,
            })
            .expect("tile row");
        assert_eq!(row, (0, 5));
        let portrait = layout.rects[0];
        let landscape = layout.rects[1];
        let square = layout.rects[2];
        assert!(portrait.3 > square.3);
        assert!(square.3 > landscape.3);
        let right = layout
            .rects
            .iter()
            .map(|rect| rect.0 + rect.2)
            .fold(0.0f32, f32::max);
        assert!((right - (width - PAD_RIGHT)).abs() < 0.5);
        let portrait_center = portrait.1 + portrait.3 * 0.5;
        let landscape_center = landscape.1 + landscape.3 * 0.5;
        assert!((portrait_center - landscape_center).abs() < 0.01);
    }

    #[test]
    fn fill_rows_stretch_to_the_width() {
        let now = chrono::Local::now().timestamp_millis();
        let aspects = vec![1.0, 1.0, 1.0, 1.0];
        let width = 1000.0;
        let layout =
            GridLayout::compute_times(&[now; 4], &aspects, width, now, 200.0, ViewMode::Fill);
        let right = layout
            .rects
            .iter()
            .map(|rect| rect.0 + rect.2)
            .fold(0.0f32, f32::max);
        assert!((right - (width - PAD_RIGHT)).abs() < 1.0);
        assert!(layout.rects.iter().all(|rect| rect.2 > 200.0));
    }

    #[test]
    fn fill_closes_moderate_gaps_at_small_zoom() {
        let now = chrono::Local::now().timestamp_millis();
        let aspects = vec![1.0; 5];
        let width = 1240.0;
        let layout =
            GridLayout::compute_times(&[now; 5], &aspects, width, now, 96.0, ViewMode::Fill);
        let right = layout
            .rects
            .iter()
            .map(|rect| rect.0 + rect.2)
            .fold(0.0f32, f32::max);
        assert!((right - (width - PAD_RIGHT)).abs() < 0.5);
    }

    #[test]
    fn fill_does_not_overflow_at_small_zoom_or_narrow_width() {
        let now = chrono::Local::now().timestamp_millis();
        let aspects = vec![
            0.667, 1.5, 1.0, 0.75, 1.333, 0.55, 2.0, 1.0, 0.8, 1.6, 0.7, 1.2,
        ];
        let times = vec![now; aspects.len()];
        for (width, target) in [(1240.0, 96.0), (720.0, 96.0), (720.0, 320.0)] {
            let layout =
                GridLayout::compute_times(&times, &aspects, width, now, target, ViewMode::Fill);
            for rect in &layout.rects {
                assert!(rect.0 >= PAD_X - 0.5);
                assert!(rect.0 + rect.2 <= width - PAD_RIGHT + 0.5);
            }
        }
    }

    #[test]
    fn river_and_fill_do_not_overflow_with_extreme_portraits() {
        let now = chrono::Local::now().timestamp_millis();
        let aspects = vec![0.35; 20];
        let times = vec![now; aspects.len()];
        for mode in [ViewMode::River, ViewMode::Fill] {
            for (width, target) in [(720.0, 96.0), (720.0, 320.0), (1240.0, 96.0)] {
                let layout = GridLayout::compute_times(&times, &aspects, width, now, target, mode);
                for rect in &layout.rects {
                    assert!(rect.0 >= PAD_X - 0.5);
                    assert!(rect.0 + rect.2 <= width - PAD_RIGHT + 0.5);
                }
            }
        }
    }

    #[test]
    fn square_keeps_date_groups_together_on_shared_rows() {
        let now = chrono::Local::now().timestamp_millis();
        let noon = util::local_day_start_ms(now).expect("local midnight") + 12 * 3_600_000;
        let day = 86_400_000i64;
        // With 4 columns, the 3 photos for the second date must move together
        // to the next row. They share that row with the following date.
        let times = vec![
            noon,
            noon,
            noon,
            noon,
            noon - day,
            noon - day,
            noon - day,
            noon - 2 * day,
        ];
        let aspects = vec![1.0; times.len()];
        let width = 1000.0;
        let layout =
            GridLayout::compute_times(&times, &aspects, width, now, 200.0, ViewMode::Square);
        let tile_rows: Vec<(usize, usize)> = layout
            .rows
            .iter()
            .filter_map(|row| match &row.kind {
                RowKind::Tiles { start, end } => Some((*start, *end)),
                _ => None,
            })
            .collect();
        assert_eq!(tile_rows, vec![(0, 4), (4, 8)]);
        let headers: Vec<&Vec<HeaderLabel>> = layout
            .rows
            .iter()
            .filter_map(|row| match &row.kind {
                RowKind::Header { labels } => Some(labels),
                _ => None,
            })
            .collect();
        assert_eq!(headers.len(), 2);
        assert_eq!(headers[0].len(), 1);
        assert_eq!(headers[1].len(), 2);
        assert!(headers[1][0].x < headers[1][1].x);
        assert!(headers[1][1].x < layout.content_right);
        let second_tile_row = layout
            .rows
            .iter()
            .find(|row| matches!(&row.kind, RowKind::Tiles { start: 4, .. }))
            .expect("second tile row");
        assert_eq!(second_tile_row.dividers.len(), 1);
        for rect in &layout.rects {
            assert!(rect.0 >= PAD_X - 0.5);
            assert!(rect.0 + rect.2 <= width - PAD_RIGHT + 0.5);
        }
    }

    #[test]
    fn square_does_not_repeat_continued_date_label_on_shared_row() {
        let now = chrono::Local::now().timestamp_millis();
        let noon = util::local_day_start_ms(now).expect("local midnight") + 12 * 3_600_000;
        let day = 86_400_000i64;
        // A date with 5 photos wraps after 4 in a 4-column row. Its last photo
        // shares the next row with a new date; only the new date gets a label.
        let times = vec![noon, noon, noon, noon, noon, noon - day, noon - day];
        let aspects = vec![1.0; times.len()];
        let width = 1000.0;
        let layout =
            GridLayout::compute_times(&times, &aspects, width, now, 200.0, ViewMode::Square);
        let tile_rows: Vec<(usize, usize)> = layout
            .rows
            .iter()
            .filter_map(|row| match &row.kind {
                RowKind::Tiles { start, end } => Some((*start, *end)),
                _ => None,
            })
            .collect();
        assert_eq!(tile_rows, vec![(0, 4), (4, 7)]);
        let headers: Vec<&Vec<HeaderLabel>> = layout
            .rows
            .iter()
            .filter_map(|row| match &row.kind {
                RowKind::Header { labels } => Some(labels),
                _ => None,
            })
            .collect();
        assert_eq!(headers.len(), 2);
        assert_eq!(headers[0].len(), 1);
        assert_eq!(headers[1].len(), 1);
        assert_eq!(headers[1][0].x, layout.rects[5].0);
        let second_tile_row = layout
            .rows
            .iter()
            .find(|row| matches!(&row.kind, RowKind::Tiles { start: 4, .. }))
            .expect("second tile row");
        assert_eq!(second_tile_row.dividers.len(), 1);
        assert_eq!(second_tile_row.dividers[0], layout.rects[5].0 - GAP * 0.5);
        for rect in &layout.rects {
            assert!(rect.0 >= PAD_X - 0.5);
            assert!(rect.0 + rect.2 <= width - PAD_RIGHT + 0.5);
        }
    }

    #[test]
    fn all_modes_share_rows_between_small_days() {
        let now = chrono::Local::now().timestamp_millis();
        let noon = util::local_day_start_ms(now).expect("local midnight") + 12 * 3_600_000;
        let times = vec![noon, noon - 86_400_000];
        let aspects = vec![1.0; 2];
        let width = 1000.0;
        for mode in [ViewMode::Square, ViewMode::River, ViewMode::Fill] {
            let layout = GridLayout::compute_times(&times, &aspects, width, now, 200.0, mode);
            let tile_rows: Vec<(usize, usize)> = layout
                .rows
                .iter()
                .filter_map(|row| match &row.kind {
                    RowKind::Tiles { start, end } => Some((*start, *end)),
                    _ => None,
                })
                .collect();
            assert_eq!(tile_rows, vec![(0, 2)]);
            let labels = layout
                .rows
                .iter()
                .find_map(|row| match &row.kind {
                    RowKind::Header { labels } => Some(labels),
                    _ => None,
                })
                .expect("shared date header");
            assert_eq!(labels.len(), 2);
            let tile_row = layout
                .rows
                .iter()
                .find(|row| matches!(row.kind, RowKind::Tiles { .. }))
                .expect("tile row");
            assert_eq!(tile_row.dividers.len(), 1);
            for rect in &layout.rects {
                assert!(rect.0 >= PAD_X - 0.5);
                assert!(rect.0 + rect.2 <= width - PAD_RIGHT + 0.5);
            }
        }
    }

    #[test]
    fn river_and_fill_keep_small_date_groups_together() {
        let now = chrono::Local::now().timestamp_millis();
        let noon = util::local_day_start_ms(now).expect("local midnight") + 12 * 3_600_000;
        let day = 86_400_000i64;
        let times = vec![noon, noon, noon - day, noon - day];
        let aspects = vec![1.0; 4];
        let width = 700.0;
        for mode in [ViewMode::River, ViewMode::Fill] {
            let layout = GridLayout::compute_times(&times, &aspects, width, now, 200.0, mode);
            let tile_rows: Vec<(usize, usize)> = layout
                .rows
                .iter()
                .filter_map(|row| match &row.kind {
                    RowKind::Tiles { start, end } => Some((*start, *end)),
                    _ => None,
                })
                .collect();
            assert_eq!(tile_rows, vec![(0, 4)]);
            let labels = layout
                .rows
                .iter()
                .find_map(|row| match &row.kind {
                    RowKind::Header { labels } => Some(labels),
                    _ => None,
                })
                .expect("shared date header");
            assert_eq!(labels.len(), 2);
            for rect in &layout.rects {
                assert!(rect.0 >= PAD_X - 0.5);
                assert!(rect.0 + rect.2 <= width - PAD_RIGHT + 0.5);
            }
        }
    }

    #[test]
    fn fill_avoids_single_photo_rows_in_narrow_window_at_max_zoom() {
        let now = chrono::Local::now().timestamp_millis();
        let aspects = vec![1.0; 9];
        let width = 720.0;
        let layout =
            GridLayout::compute_times(&[now; 9], &aspects, width, now, 320.0, ViewMode::Fill);
        let mut tile_rows = 0;
        for row in &layout.rows {
            if let RowKind::Tiles { start, end } = row.kind {
                tile_rows += 1;
                assert!(end - start >= 2, "singleton row found");
                let right = (start..end)
                    .map(|k| layout.rects[k].0 + layout.rects[k].2)
                    .fold(0.0f32, f32::max);
                assert!((right - (width - PAD_RIGHT)).abs() < 0.5);
            }
        }
        assert!(tile_rows > 1);
    }
}

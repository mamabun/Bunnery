use std::time::Duration;

use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontId, Id, Rect, RichText, Sense, Stroke, Ui, Vec2,
    pos2, vec2,
};

use crate::app::BunneryApp;
use crate::ui::{icons, theme};
use crate::util;

const INFO_PANEL_WIDTH: f32 = 320.0;
const RAW_PANEL_WIDTH: f32 = 300.0;

enum Action {
    None,
    Close,
    Prev,
    Next,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ToggleFavorite,
    ToggleDislike,
}

pub fn show(app: &mut BunneryApp, root: &mut Ui) {
    let ctx = root.ctx().clone();
    let Some((position, total, photo_index)) = app.viewer.as_ref().and_then(|v| {
        let photo_index = *v.playlist.get(v.pos)?;
        Some((v.pos, v.playlist.len(), photo_index))
    }) else {
        app.close_viewer();
        return;
    };
    let Some(photo) = app.photos.get(photo_index).cloned() else {
        app.close_viewer();
        return;
    };
    let id = photo.id();
    let location = app.locations.get(&photo.key()).copied();
    let exif = app.viewer.as_ref().and_then(|viewer| viewer.exif.clone());
    let exif_loading = app.viewer.as_ref().is_some_and(|viewer| viewer.loading);
    let is_raw = util::is_raw_path(&photo.path);
    let can_edit =
        util::is_editable_image_path(&photo.path) && !crate::cloud::is_online_only(&photo.path);
    let mut raw_adj = if is_raw {
        Some(
            app.viewer
                .as_ref()
                .and_then(|viewer| viewer.raw.clone())
                .unwrap_or_default(),
        )
    } else {
        None
    };
    let mut raw_status = app
        .viewer
        .as_ref()
        .and_then(|viewer| viewer.raw_status.clone());
    let mut show_original = app
        .viewer
        .as_ref()
        .is_some_and(|viewer| viewer.raw_show_original);
    let mut left_open = (is_raw || can_edit)
        && app
            .viewer
            .as_ref()
            .is_some_and(|viewer| viewer.left_panel_open);
    let mut right_open = app
        .viewer
        .as_ref()
        .is_some_and(|viewer| viewer.right_panel_open);
    let can_export = app
        .raw_base
        .as_ref()
        .is_some_and(|(base_id, _)| *base_id == id);
    let edit_mode = can_edit && left_open;
    if edit_mode && !app.ensure_edit_state(&ctx) {
        app.request_edit_base(&ctx);
    }
    let mut edit = app.viewer.as_mut().and_then(|viewer| viewer.edit.take());
    if !edit_mode {
        if let Some(edit_state) = edit.as_ref()
            && let Some(viewer) = app.viewer.as_mut()
        {
            viewer.edit_strokes = edit_state.strokes.clone();
            viewer.edit_tool = edit_state.tool;
            viewer.edit_color = edit_state.color;
        }
        app.edit_base = None;
        edit = None;
    }
    let mut edit_status = app
        .viewer
        .as_ref()
        .and_then(|viewer| viewer.edit_status.clone());

    // Keyboard shortcuts. Do not fire while a text field has focus.
    let mut action = Action::None;
    if !ctx.egui_wants_keyboard_input() {
        ctx.input(|i| {
            if i.key_pressed(egui::Key::Escape) {
                action = Action::Close;
            } else if i.key_pressed(egui::Key::ArrowLeft) {
                action = Action::Prev;
            } else if i.key_pressed(egui::Key::ArrowRight) {
                action = Action::Next;
            } else if i.key_pressed(egui::Key::Plus) || i.key_pressed(egui::Key::Equals) {
                action = Action::ZoomIn;
            } else if i.key_pressed(egui::Key::Minus) {
                action = Action::ZoomOut;
            } else if i.key_pressed(egui::Key::Num0) {
                action = Action::ZoomReset;
            } else if i.key_pressed(egui::Key::F) {
                action = Action::ToggleFavorite;
            } else if i.key_pressed(egui::Key::D) {
                action = Action::ToggleDislike;
            }
        });
    }

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(theme::viewer_bg()))
        .show(root, |ui| {
            let screen = ui.max_rect();
            let top_height = 60.0;
            let left_width = if left_open {
                RAW_PANEL_WIDTH.min((screen.width() * 0.28).max(220.0))
            } else {
                0.0
            };
            let panel_width = if right_open {
                INFO_PANEL_WIDTH.min((screen.width() - left_width - 360.0).max(240.0))
            } else {
                0.0
            };
            let left_rect = Rect::from_min_max(
                pos2(screen.left(), screen.top() + top_height),
                pos2(screen.left() + left_width, screen.bottom()),
            );
            let panel_rect = Rect::from_min_max(
                pos2(screen.right() - panel_width, screen.top() + top_height),
                screen.max,
            );
            let image_area = Rect::from_min_max(
                pos2(screen.left() + left_width, screen.top() + top_height),
                pos2(screen.right() - panel_width, screen.bottom()),
            );

            let now = ctx.input(|i| i.time);
            let has_texture = app.viewer_textures.contains_key(&id);
            let (
                mut zoom,
                mut pan,
                mut swipe_active,
                mut swipe_dx,
                mut wheel_acc,
                mut wheel_scroll_last,
                mut wheel_lock,
                slide_dir,
                slide_started,
            ) = app
                .viewer
                .as_ref()
                .map(|v| {
                    (
                        v.zoom,
                        v.pan,
                        v.swipe_active,
                        v.swipe_dx,
                        v.wheel_acc,
                        v.wheel_scroll_last,
                        v.wheel_lock,
                        v.slide_dir,
                        v.slide_started,
                    )
                })
                .unwrap_or((1.0, Vec2::ZERO, false, 0.0, 0.0, 0.0, false, 0.0, 0.0));

            // Fit size for the current photo.
            let pad = 28.0;
            let available = image_area.shrink(pad).size();
            let texture_size = app
                .viewer_textures
                .get(&id)
                .map(|t| t.resolution())
                .unwrap_or([1, 1]);
            let image_w = texture_size[0].max(1) as f32;
            let image_h = texture_size[1].max(1) as f32;
            let fit_scale = (available.x / image_w).min(available.y / image_h).max(0.01);
            let scale = fit_scale * zoom;
            let drawn = Vec2::new(image_w * scale, image_h * scale);
            let edit_active = edit_mode && edit.is_some();

            // Image interaction: wheel zoom, drag pan, double-click zoom,
            // pinch zoom, swipe left/right and two-finger horizontal trackpad swipe.
            let image_response = ui.interact(
                image_area,
                Id::unique("viewer_image"),
                Sense::click_and_drag(),
            );
            let mut changed = false;
            let mut gesture_step = 0i32;
            let swipe_threshold = (image_area.width() * 0.12).clamp(64.0, 140.0);
            let wheel_threshold = 70.0f32;
            if !edit_active && zoom <= 1.0 {
                if image_response.drag_started() {
                    swipe_active = true;
                    swipe_dx = 0.0;
                }
                if swipe_active && image_response.dragged() {
                    swipe_dx += image_response.drag_delta().x;
                    let limit = image_area.width() * 0.65;
                    swipe_dx = swipe_dx.clamp(-limit, limit);
                }
                if image_response.drag_stopped() && swipe_active {
                    swipe_active = false;
                    if swipe_dx <= -swipe_threshold {
                        gesture_step = 1;
                    } else if swipe_dx >= swipe_threshold {
                        gesture_step = -1;
                    }
                    swipe_dx = 0.0;
                }
            } else if swipe_active {
                swipe_active = false;
                swipe_dx = 0.0;
            }
            if let Some(pointer) = image_response.hover_pos() {
                let scroll_vec = ctx.input(|i| i.smooth_scroll_delta);
                let scroll = scroll_vec.y;
                let horizontal = scroll_vec.x;
                let horizontal_dominant =
                    horizontal.abs() > 0.5 && horizontal.abs() > scroll.abs() * 1.5;
                let pinch = ctx.input(|i| i.zoom_delta());
                let mut factor = 1.0f32;
                if scroll.abs() > 0.01 && !horizontal_dominant {
                    factor *= (scroll * 0.0022).exp();
                }
                if (pinch - 1.0).abs() > 0.001 {
                    factor *= pinch;
                }
                if (factor - 1.0).abs() > 0.0001 && has_texture {
                    let new_zoom = (zoom * factor).clamp(1.0, 8.0);
                    if (new_zoom - zoom).abs() > 0.0001 {
                        // Keep the point under the cursor in place while zooming.
                        let offset = pointer - image_area.center() - pan;
                        pan -= offset * (new_zoom / zoom - 1.0);
                        zoom = new_zoom;
                        changed = true;
                    }
                }
                if horizontal.abs() > 0.01 {
                    if !edit_active && zoom <= 1.0 {
                        if now - wheel_scroll_last > 0.25 {
                            wheel_lock = false;
                            wheel_acc = 0.0;
                        }
                        wheel_scroll_last = now;
                        if !wheel_lock {
                            wheel_acc += horizontal;
                            if wheel_acc <= -wheel_threshold {
                                gesture_step = 1;
                                wheel_lock = true;
                                wheel_acc = 0.0;
                            } else if wheel_acc >= wheel_threshold {
                                gesture_step = -1;
                                wheel_lock = true;
                                wheel_acc = 0.0;
                            }
                        }
                    } else if zoom > 1.0 && !edit_active {
                        pan.x += horizontal;
                        changed = true;
                    }
                }
            }
            if !edit_active && image_response.dragged() && zoom > 1.0 {
                pan += image_response.drag_delta();
                changed = true;
            }
            if !edit_active && image_response.double_clicked() && has_texture {
                if zoom > 1.01 {
                    zoom = 1.0;
                    pan = Vec2::ZERO;
                } else {
                    zoom = 2.0;
                }
                changed = true;
            }
            if zoom <= 1.0001 {
                zoom = 1.0;
                pan = Vec2::ZERO;
            } else {
                let drawn_now = Vec2::new(image_w * fit_scale * zoom, image_h * fit_scale * zoom);
                let max_pan = Vec2::new(
                    ((drawn_now.x - available.x) * 0.5).max(0.0),
                    ((drawn_now.y - available.y) * 0.5).max(0.0),
                );
                pan.x = pan.x.clamp(-max_pan.x, max_pan.x);
                pan.y = pan.y.clamp(-max_pan.y, max_pan.y);
            }
            if changed && let Some(viewer) = app.viewer.as_mut() {
                viewer.zoom = zoom;
                viewer.pan = pan;
            }
            if let Some(viewer) = app.viewer.as_mut() {
                viewer.swipe_active = swipe_active;
                viewer.swipe_dx = swipe_dx;
                viewer.wheel_acc = wheel_acc;
                viewer.wheel_scroll_last = wheel_scroll_last;
                viewer.wheel_lock = wheel_lock;
            }
            if matches!(action, Action::None) {
                if gesture_step > 0 {
                    action = Action::Next;
                } else if gesture_step < 0 {
                    action = Action::Prev;
                }
            }
            if image_response.hovered() {
                ctx.set_cursor_icon(if edit_active {
                    CursorIcon::Crosshair
                } else if zoom > 1.0 && !image_response.dragged() {
                    CursorIcon::Grab
                } else if image_response.dragged() {
                    CursorIcon::Grabbing
                } else {
                    CursorIcon::Default
                });
            }
            let image_rect = Rect::from_center_size(image_area.center() + pan, drawn);

            // Slide the new photo in from the side after stepping, and follow
            // the pointer while a swipe is in progress.
            let slide_seconds = 0.24;
            let slide_progress = if slide_dir != 0.0 {
                (((now - slide_started) / slide_seconds) as f32).clamp(0.0, 1.0)
            } else {
                1.0
            };
            if slide_dir != 0.0 {
                if slide_progress >= 1.0 {
                    if let Some(viewer) = app.viewer.as_mut()
                        && (viewer.slide_started - slide_started).abs() < 1e-9
                    {
                        viewer.slide_dir = 0.0;
                    }
                } else {
                    ctx.request_repaint();
                }
            }
            let slide_ease = 1.0 - (1.0 - slide_progress).powi(3);
            let slide_x = if slide_dir != 0.0 {
                slide_dir * image_area.width() * (1.0 - slide_ease)
            } else {
                0.0
            };
            let drag_x = if swipe_active { swipe_dx } else { 0.0 };
            let draw_rect = image_rect.translate(vec2(slide_x + drag_x, 0.0));

            // Draw or pick on the image while the edit panel is open.
            if let Some(edit_state) = edit.as_mut()
                && edit_active
            {
                let image_size = edit_state.edited.resolution();
                if edit_state.picking {
                    if image_response.clicked()
                        && let Some(pos) = image_response.interact_pointer_pos()
                        && let Some(point) = screen_to_image(pos, image_rect, image_size)
                        && let Some(rgb) = edit_state.pick_color(point)
                    {
                        edit_state.set_color_rgb(rgb);
                        edit_state.picking = false;
                        edit_status =
                            Some(format!("Picked {}", crate::image_edit::format_hex(rgb)));
                    }
                } else {
                    if (image_response.drag_started()
                        || (image_response.dragged() && edit_state.current.is_none()))
                        && let Some(pos) = image_response.interact_pointer_pos()
                        && let Some(point) = screen_to_image(pos, image_rect, image_size)
                        && let Some(dirty) = edit_state.begin_stroke(point)
                    {
                        edit_status = None;
                        app.update_edit_texture(&ctx, edit_state, Some(dirty));
                    }
                    if image_response.dragged()
                        && edit_state.current.is_some()
                        && let Some(pos) = image_response.interact_pointer_pos()
                        && let Some(point) = screen_to_image_clamped(pos, image_rect, image_size)
                        && let Some(dirty) = edit_state.extend_stroke(point)
                    {
                        app.update_edit_texture(&ctx, edit_state, Some(dirty));
                    }
                    if image_response.drag_stopped() && edit_state.current.is_some() {
                        edit_state.end_stroke();
                    }
                    if image_response.clicked()
                        && let Some(pos) = image_response.interact_pointer_pos()
                        && let Some(point) = screen_to_image(pos, image_rect, image_size)
                    {
                        if let Some(dirty) = edit_state.begin_stroke(point) {
                            edit_status = None;
                            app.update_edit_texture(&ctx, edit_state, Some(dirty));
                        }
                        edit_state.end_stroke();
                    }
                }
            }

            // Draw the photo (or a loading / error state).
            let painter = ui.painter().with_clip_rect(image_area);
            if let Some(texture) = app.viewer_textures.get(&id) {
                painter.image(
                    texture.id(),
                    draw_rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                let (loading, error) = app
                    .viewer
                    .as_ref()
                    .map(|v| (v.loading, v.error.clone()))
                    .unwrap_or((true, None));
                if loading {
                    let spinner_rect = Rect::from_center_size(
                        image_area.center() - Vec2::new(0.0, 14.0),
                        Vec2::splat(36.0),
                    );
                    draw_spinner(&painter, spinner_rect, ctx.input(|i| i.time));
                    let loading_text = match app.viewer.as_ref().and_then(|v| v.downloading) {
                        Some(provider) => {
                            format!("Downloading from {}…", provider.label())
                        }
                        None => "Loading…".to_string(),
                    };
                    painter.text(
                        image_area.center() + Vec2::new(0.0, 34.0),
                        Align2::CENTER_CENTER,
                        loading_text,
                        FontId::proportional(14.0),
                        theme::text_dim(),
                    );
                } else {
                    let icon_rect = Rect::from_center_size(
                        image_area.center() - Vec2::new(0.0, 30.0),
                        Vec2::splat(54.0),
                    );
                    icons::photos(&painter, icon_rect, theme::text_dim().gamma_multiply(0.6));
                    let text_width = (image_area.width() - 140.0).clamp(160.0, 520.0);
                    let galley = painter.layout(
                        error.unwrap_or_else(|| "This image could not be opened.".to_string()),
                        theme::bold(16.0),
                        theme::text(),
                        text_width,
                    );
                    let size = galley.size();
                    let top = image_area.center().y - 4.0;
                    painter.galley(
                        pos2(image_area.center().x - size.x * 0.5, top),
                        galley,
                        theme::text(),
                    );
                    painter.text(
                        pos2(image_area.center().x, top + size.y + 16.0),
                        Align2::CENTER_CENTER,
                        photo.file_name(),
                        FontId::proportional(13.0),
                        theme::text_dim(),
                    );
                }
            }

            // Previous / next buttons over the image area.
            let nav_size = 44.0;
            let nav_y = image_area.center().y;
            if position > 0 {
                let rect = Rect::from_center_size(
                    pos2(image_area.left() + 36.0, nav_y),
                    Vec2::splat(nav_size),
                );
                let response =
                    icons::round_button(ui, rect, ("viewer_prev", 0u8), 18, 46, |p, r, c| {
                        icons::arrow_left(p, r.shrink(10.0), c);
                    });
                if response.on_hover_text("Previous (Left arrow)").clicked() {
                    action = Action::Prev;
                }
            }
            if position + 1 < total {
                let rect = Rect::from_center_size(
                    pos2(image_area.right() - 36.0, nav_y),
                    Vec2::splat(nav_size),
                );
                let response =
                    icons::round_button(ui, rect, ("viewer_next", 0u8), 18, 46, |p, r, c| {
                        icons::arrow_right(p, r.shrink(10.0), c);
                    });
                if response.on_hover_text("Next (Right arrow)").clicked() {
                    action = Action::Next;
                }
            }

            // Top bar.
            let top = Rect::from_min_size(screen.min, vec2(screen.width(), top_height));
            ui.painter()
                .rect_filled(top, CornerRadius::ZERO, theme::viewer_bg());
            ui.painter().line_segment(
                [
                    pos2(top.left(), top.bottom()),
                    pos2(top.right(), top.bottom()),
                ],
                Stroke::new(1.0, theme::separator()),
            );

            let back_rect =
                Rect::from_center_size(pos2(top.left() + 36.0, top.center().y), Vec2::splat(38.0));
            let back =
                icons::round_button(ui, back_rect, ("viewer_back", 0u8), 16, 40, |p, r, c| {
                    icons::arrow_left(p, r.shrink(9.0), c);
                });
            if back.on_hover_text("Back (Esc)").clicked() {
                action = Action::Close;
            }

            let title_x = top.left() + 70.0;
            let right_controls_width = if can_edit { 380.0 } else { 322.0 };
            let text_clip = Rect::from_min_max(
                pos2(title_x, top.top()),
                pos2(
                    (top.right() - right_controls_width).max(title_x + 10.0),
                    top.bottom(),
                ),
            );
            let text_painter = ui.painter().with_clip_rect(text_clip);
            text_painter.text(
                pos2(title_x, top.center().y - 10.0),
                Align2::LEFT_CENTER,
                photo.file_name(),
                theme::bold(15.0),
                theme::text(),
            );
            let mut meta = util::full_datetime_label(photo.timeline_time());
            if photo.width > 0 && photo.height > 0 {
                meta.push_str(&format!("  ·  {} × {}", photo.width, photo.height));
            }
            if photo.size > 0 {
                meta.push_str(&format!("  ·  {}", util::format_bytes(photo.size)));
            }
            if let Some(provider) = crate::cloud::provider_for(&photo.path) {
                meta.push_str(&format!("  ·  {}", provider.label()));
                if app.viewer.as_ref().is_some_and(|v| v.downloading.is_some()) {
                    meta.push_str(" (downloading)");
                }
            }
            text_painter.text(
                pos2(title_x, top.center().y + 11.0),
                Align2::LEFT_CENTER,
                meta,
                FontId::proportional(12.0),
                theme::text_dim(),
            );

            // Right-side zoom controls: Fit, +, percentage, −.
            let mut cursor_x = top.right() - 16.0;
            let fit_rect =
                Rect::from_center_size(pos2(cursor_x - 22.0, top.center().y), vec2(46.0, 30.0));
            let fit = icons::text_button(ui, fit_rect, ("viewer_fit", 0u8), "Fit");
            if fit.on_hover_text("Fit to window (0)").clicked() {
                action = Action::ZoomReset;
            }
            cursor_x -= 54.0;

            let plus_rect =
                Rect::from_center_size(pos2(cursor_x - 17.0, top.center().y), Vec2::splat(34.0));
            let plus =
                icons::round_button(ui, plus_rect, ("viewer_plus", 0u8), 0, 34, |p, r, c| {
                    icons::plus(p, r.shrink(8.0), c);
                });
            if plus.on_hover_text("Zoom in (+)").clicked() {
                action = Action::ZoomIn;
            }
            cursor_x -= 42.0;

            let zoom_text = if has_texture {
                format!("{}%", (fit_scale * zoom * 100.0).round() as i32)
            } else {
                "—".to_string()
            };
            ui.painter().text(
                pos2(cursor_x - 27.0, top.center().y),
                Align2::CENTER_CENTER,
                zoom_text,
                FontId::proportional(13.0),
                theme::text_dim(),
            );
            cursor_x -= 56.0;

            let minus_rect =
                Rect::from_center_size(pos2(cursor_x - 17.0, top.center().y), Vec2::splat(34.0));
            let minus =
                icons::round_button(ui, minus_rect, ("viewer_minus", 0u8), 0, 34, |p, r, c| {
                    icons::minus(p, r.shrink(8.0), c);
                });
            if minus.on_hover_text("Zoom out (−)").clicked() {
                action = Action::ZoomOut;
            }
            cursor_x -= 42.0;

            let rating = app.rating_of(&photo);
            let favorite = rating == crate::rating::Rating::Favorite;
            let star_rect =
                Rect::from_center_size(pos2(cursor_x - 17.0, top.center().y), Vec2::splat(34.0));
            let star = icons::round_button(ui, star_rect, ("viewer_fav", 0u8), 0, 34, |p, r, c| {
                icons::star(
                    p,
                    r.shrink(8.0),
                    if favorite { theme::favorite_color() } else { c },
                    favorite,
                );
            });
            let star_tip = if favorite {
                "Remove from favorites (F)"
            } else {
                "Add to favorites (F)"
            };
            if star.on_hover_text(star_tip).clicked() {
                action = Action::ToggleFavorite;
            }
            cursor_x -= 42.0;

            let disliked = rating == crate::rating::Rating::Disliked;
            let dislike_rect =
                Rect::from_center_size(pos2(cursor_x - 17.0, top.center().y), Vec2::splat(34.0));
            let dislike = icons::round_button(
                ui,
                dislike_rect,
                ("viewer_dislike", 0u8),
                0,
                34,
                |p, r, c| {
                    icons::broken_star(
                        p,
                        r.shrink(8.0),
                        if disliked { theme::dislike_color() } else { c },
                        disliked,
                    );
                },
            );
            let dislike_tip = if disliked {
                "Remove dislike (D)"
            } else {
                "Mark as disliked (D)"
            };
            if dislike.on_hover_text(dislike_tip).clicked() {
                action = Action::ToggleDislike;
            }

            if can_edit {
                let edit_rect =
                    Rect::from_center_size(pos2(cursor_x - 67.0, top.center().y), vec2(50.0, 30.0));
                let edit_button =
                    icons::text_button(ui, edit_rect, ("viewer_edit_toggle", 0u8), "Edit");
                let edit_tip = if left_open {
                    "Hide edit panel"
                } else {
                    "Edit photo"
                };
                if edit_button.on_hover_text(edit_tip).clicked() {
                    left_open = !left_open;
                    if let Some(viewer) = app.viewer.as_mut() {
                        viewer.left_panel_open = left_open;
                    }
                }
            }

            if right_open {
                if show_info_panel(
                    app,
                    &ctx,
                    ui,
                    panel_rect,
                    &photo,
                    exif.as_ref(),
                    exif_loading,
                    location,
                ) {
                    right_open = false;
                    if let Some(viewer) = app.viewer.as_mut() {
                        viewer.right_panel_open = false;
                    }
                }
            } else {
                let rect = Rect::from_center_size(
                    pos2(image_area.right() - 22.0, image_area.top() + 22.0),
                    Vec2::splat(34.0),
                );
                let show =
                    icons::round_button(ui, rect, ("viewer_show_info", 0u8), 18, 46, |p, r, c| {
                        icons::arrow_left(p, r.shrink(9.0), c);
                    });
                if show.on_hover_text("Show info panel").clicked() {
                    right_open = true;
                    if let Some(viewer) = app.viewer.as_mut() {
                        viewer.right_panel_open = true;
                    }
                }
            }

            if let Some(adj) = raw_adj.as_mut() {
                if left_open {
                    let result = show_raw_panel(
                        ui,
                        left_rect,
                        adj,
                        can_export,
                        raw_status.as_deref(),
                        show_original,
                    );
                    if result.collapse {
                        left_open = false;
                        if let Some(viewer) = app.viewer.as_mut() {
                            viewer.left_panel_open = false;
                        }
                    }
                    if result.changed {
                        show_original = false;
                        if let Some(viewer) = app.viewer.as_mut() {
                            viewer.raw = Some(adj.clone());
                            viewer.raw_status = None;
                            viewer.raw_show_original = false;
                        }
                        raw_status = None;
                        app.update_raw_preview(&ctx);
                    }
                    if let Some(show) = result.before_toggle {
                        show_original = show;
                        if let Some(viewer) = app.viewer.as_mut() {
                            viewer.raw_show_original = show;
                        }
                        app.update_raw_preview(&ctx);
                    }
                    if let Some(format) = result.export {
                        if let Some(viewer) = app.viewer.as_mut() {
                            viewer.raw = Some(adj.clone());
                        }
                        let message = match app.export_raw_preview(&photo, format) {
                            Ok(path) => format!(
                                "Saved {}",
                                path.file_name()
                                    .and_then(|name| name.to_str())
                                    .unwrap_or("copy")
                            ),
                            Err(error) => format!("Could not save: {error}"),
                        };
                        raw_status = Some(message.clone());
                        if let Some(viewer) = app.viewer.as_mut() {
                            viewer.raw_status = Some(message);
                        }
                    }
                } else {
                    let rect = Rect::from_center_size(
                        pos2(image_area.left() + 22.0, image_area.top() + 22.0),
                        Vec2::splat(34.0),
                    );
                    let show = icons::round_button(
                        ui,
                        rect,
                        ("viewer_show_develop", 0u8),
                        18,
                        46,
                        |p, r, c| {
                            icons::arrow_right(p, r.shrink(9.0), c);
                        },
                    );
                    if show.on_hover_text("Show develop panel").clicked() {
                        left_open = true;
                        if let Some(viewer) = app.viewer.as_mut() {
                            viewer.left_panel_open = true;
                        }
                    }
                }
            }

            if can_edit && left_open {
                if let Some(edit_state) = edit.as_mut() {
                    let result =
                        show_edit_panel(ui, left_rect, edit_state, edit_status.as_deref(), &ctx);
                    if result.hide {
                        left_open = false;
                        if let Some(viewer) = app.viewer.as_mut() {
                            viewer.left_panel_open = false;
                        }
                    }
                    if result.changed {
                        edit_status = None;
                        app.update_edit_texture(&ctx, edit_state, None);
                    }
                    if let Some(format) = result.save {
                        let message = match app.export_edited_image(&photo, format, edit_state) {
                            Ok(path) => format!(
                                "Saved {}",
                                path.file_name()
                                    .and_then(|name| name.to_str())
                                    .unwrap_or("copy")
                            ),
                            Err(error) => format!("Could not save: {error}"),
                        };
                        edit_status = Some(message);
                    }
                } else {
                    show_edit_loading_panel(ui, left_rect, edit_status.as_deref());
                }
            }
        });

    let keep_edit = edit_mode && left_open;
    if let Some(viewer) = app.viewer.as_mut() {
        if keep_edit {
            viewer.edit = edit;
        } else {
            if !left_open && let Some(edit_state) = edit.as_ref() {
                viewer.edit_strokes = edit_state.strokes.clone();
                viewer.edit_tool = edit_state.tool;
                viewer.edit_color = edit_state.color;
            }
            viewer.edit = None;
        }
        viewer.edit_status = edit_status;
        if !keep_edit {
            viewer.edit_failed = false;
        }
    }
    if !keep_edit {
        app.edit_base = None;
    }

    if let Some(viewer) = &app.viewer
        && viewer.loading
    {
        ctx.request_repaint_after(Duration::from_millis(60));
    }

    match action {
        Action::None => {}
        Action::Close => app.close_viewer(),
        Action::Prev => app.step_viewer(&ctx, -1),
        Action::Next => app.step_viewer(&ctx, 1),
        Action::ZoomIn => app.zoom_viewer(1.25),
        Action::ZoomOut => app.zoom_viewer(1.0 / 1.25),
        Action::ZoomReset => app.reset_viewer_zoom(),
        Action::ToggleFavorite => app.toggle_favorite_current(),
        Action::ToggleDislike => app.toggle_dislike_current(),
    }
}

fn screen_to_image(pos: egui::Pos2, image_rect: Rect, size: [usize; 2]) -> Option<[f32; 2]> {
    if !image_rect.contains(pos) || image_rect.width() <= 0.0 || image_rect.height() <= 0.0 {
        return None;
    }
    let u = (pos.x - image_rect.left()) / image_rect.width();
    let v = (pos.y - image_rect.top()) / image_rect.height();
    Some([u * size[0] as f32, v * size[1] as f32])
}

fn screen_to_image_clamped(
    pos: egui::Pos2,
    image_rect: Rect,
    size: [usize; 2],
) -> Option<[f32; 2]> {
    if image_rect.width() <= 0.0 || image_rect.height() <= 0.0 {
        return None;
    }
    let u = ((pos.x - image_rect.left()) / image_rect.width()).clamp(0.0, 1.0);
    let v = ((pos.y - image_rect.top()) / image_rect.height()).clamp(0.0, 1.0);
    Some([
        u * (size[0].saturating_sub(1)) as f32,
        v * (size[1].saturating_sub(1)) as f32,
    ])
}

struct EditPanelResult {
    hide: bool,
    changed: bool,
    save: Option<crate::raw_develop::ExportFormat>,
}

fn show_edit_loading_panel(ui: &mut Ui, rect: Rect, status: Option<&str>) {
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, CornerRadius::ZERO, theme::panel());
    painter.line_segment(
        [rect.right_top(), rect.right_bottom()],
        Stroke::new(1.0, theme::separator()),
    );
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        status.unwrap_or("Loading image…"),
        FontId::proportional(13.0),
        theme::text_dim(),
    );
}

fn show_edit_panel(
    ui: &mut Ui,
    rect: Rect,
    edit: &mut crate::image_edit::EditState,
    status: Option<&str>,
    ctx: &egui::Context,
) -> EditPanelResult {
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, CornerRadius::ZERO, theme::panel());
    painter.line_segment(
        [rect.right_top(), rect.right_bottom()],
        Stroke::new(1.0, theme::separator()),
    );

    let mut result = EditPanelResult {
        hide: false,
        changed: false,
        save: None,
    };
    ui.scope_builder(
        egui::UiBuilder::new().id_salt("image_edit").max_rect(rect),
        |ui| {
            egui::ScrollArea::vertical()
                .id_salt("image_edit_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.add_space(14.0);
                        ui.vertical(|ui| {
                            ui.set_width((rect.width() - 28.0).max(120.0));

                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Edit")
                                        .font(theme::bold(18.0))
                                        .color(theme::text()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let hide = ui.add(egui::Button::new(
                                            RichText::new("Hide").size(12.0),
                                        ));
                                        if hide.on_hover_text("Hide edit panel").clicked() {
                                            result.hide = true;
                                        }
                                    },
                                );
                            });
                            ui.add_space(6.0);

                            section_heading(ui, "Tools");
                            ui.horizontal_wrapped(|ui| {
                                for tool in crate::image_edit::EditTool::ALL {
                                    let selected = edit.tool == tool && !edit.picking;
                                    let button = ui.add(egui::Button::selectable(
                                        selected,
                                        RichText::new(tool.label()).size(12.0),
                                    ));
                                    if button.clicked() {
                                        edit.tool = tool;
                                        edit.picking = false;
                                    }
                                }
                            });
                            ui.add_space(4.0);
                            let hint = if edit.picking {
                                "Click the image to pick a color."
                            } else if edit.tool == crate::image_edit::EditTool::Eraser {
                                "Drag on the image to erase."
                            } else {
                                "Drag on the image to draw."
                            };
                            ui.label(RichText::new(hint).size(11.5).color(theme::text_dim()));

                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(8.0);
                            section_heading(ui, "Color");

                            ui.horizontal(|ui| {
                                let (swatch_rect, _) =
                                    ui.allocate_exact_size(vec2(28.0, 22.0), Sense::hover());
                                ui.painter().rect_filled(
                                    swatch_rect,
                                    CornerRadius::same(4),
                                    Color32::from_rgb(edit.color[0], edit.color[1], edit.color[2]),
                                );
                                ui.painter().rect_stroke(
                                    swatch_rect,
                                    CornerRadius::same(4),
                                    Stroke::new(1.0, theme::separator()),
                                    egui::StrokeKind::Inside,
                                );
                                ui.label(RichText::new("Hex").size(12.0).color(theme::text()));
                                let response = ui.add(
                                    egui::TextEdit::singleline(&mut edit.hex_input)
                                        .desired_width(76.0),
                                );
                                if response.changed() {
                                    edit.apply_hex();
                                }
                            });
                            ui.add_space(6.0);

                            let wheel_size = 150.0;
                            let (wheel_rect, wheel_response) = ui.allocate_exact_size(
                                Vec2::splat(wheel_size),
                                Sense::click_and_drag(),
                            );
                            let texture_id = edit.color_wheel_texture(ctx, 160);
                            ui.painter().image(
                                texture_id,
                                wheel_rect,
                                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                                Color32::WHITE,
                            );
                            let center = wheel_rect.center();
                            let radius = wheel_size * 0.5 - 2.0;
                            let angle = edit.hsv[0].to_radians();
                            let marker = center
                                + Vec2::new(
                                    angle.cos() * edit.hsv[1] * radius,
                                    angle.sin() * edit.hsv[1] * radius,
                                );
                            ui.painter().circle_stroke(
                                marker,
                                6.0,
                                Stroke::new(2.0, Color32::WHITE),
                            );
                            ui.painter().circle_stroke(
                                marker,
                                7.5,
                                Stroke::new(1.0, Color32::from_rgba_unmultiplied(0, 0, 0, 160)),
                            );
                            if (wheel_response.clicked() || wheel_response.dragged())
                                && let Some(pos) = wheel_response.interact_pointer_pos()
                            {
                                let delta = pos - center;
                                let saturation = (delta.length() / radius).clamp(0.0, 1.0);
                                let hue = delta.y.atan2(delta.x).to_degrees().rem_euclid(360.0);
                                edit.set_hsv(hue, saturation, edit.hsv[2]);
                            }
                            ui.add_space(4.0);

                            let mut value = edit.hsv[2];
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Brightness").size(12.0).color(theme::text()),
                                );
                                ui.scope(|ui| {
                                    theme::style_slider(ui);
                                    let slider = ui.add(
                                        egui::Slider::new(&mut value, 0.0..=1.0).show_value(false),
                                    );
                                    if slider.changed() {
                                        edit.set_hsv(edit.hsv[0], edit.hsv[1], value);
                                    }
                                });
                            });
                            ui.add_space(4.0);

                            let pick = ui.add(egui::Button::selectable(
                                edit.picking,
                                RichText::new("Pick color from image").size(12.0),
                            ));
                            if pick
                                .on_hover_text("Click the image to pick a color")
                                .clicked()
                            {
                                edit.picking = !edit.picking;
                            }

                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(8.0);
                            section_heading(ui, "Actions");
                            ui.horizontal(|ui| {
                                let undo = ui.add_enabled(
                                    edit.has_edits(),
                                    egui::Button::new(RichText::new("Undo").size(12.0)),
                                );
                                if undo.clicked() && edit.undo() {
                                    result.changed = true;
                                }
                                let clear = ui.add_enabled(
                                    edit.has_edits(),
                                    egui::Button::new(RichText::new("Clear").size(12.0)),
                                );
                                if clear.clicked() && edit.clear() {
                                    result.changed = true;
                                }
                            });
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                let jpeg = ui
                                    .add(egui::Button::new(RichText::new("Save JPEG").size(12.0)));
                                if jpeg
                                    .on_hover_text("Save the image next to the original")
                                    .clicked()
                                {
                                    result.save = Some(crate::raw_develop::ExportFormat::Jpeg);
                                }
                                let png =
                                    ui.add(egui::Button::new(RichText::new("Save PNG").size(12.0)));
                                if png
                                    .on_hover_text("Save the image next to the original")
                                    .clicked()
                                {
                                    result.save = Some(crate::raw_develop::ExportFormat::Png);
                                }
                            });
                            if let Some(status) = status {
                                ui.add_space(4.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(status).size(11.5).color(theme::text_dim()),
                                    )
                                    .wrap(),
                                );
                            }
                            ui.add_space(16.0);
                        });
                    });
                });
        },
    );
    result
}

struct RawPanelResult {
    changed: bool,
    export: Option<crate::raw_develop::ExportFormat>,
    before_toggle: Option<bool>,
    collapse: bool,
}

fn show_raw_panel(
    ui: &mut Ui,
    rect: Rect,
    adj: &mut crate::raw_develop::RawAdjustments,
    can_export: bool,
    status: Option<&str>,
    show_original: bool,
) -> RawPanelResult {
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, CornerRadius::ZERO, theme::panel());
    painter.line_segment(
        [rect.right_top(), rect.right_bottom()],
        Stroke::new(1.0, theme::separator()),
    );

    let mut changed = false;
    let mut export = None;
    let mut before_toggle = None;
    let mut collapse = false;
    ui.scope_builder(
        egui::UiBuilder::new().id_salt("raw_develop").max_rect(rect),
        |ui| {
            egui::ScrollArea::vertical()
                .id_salt("raw_develop_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.add_space(14.0);
                        ui.vertical(|ui| {
                            ui.set_width((rect.width() - 28.0).max(120.0));
                            ui.spacing_mut().slider_width = (ui.available_width() - 4.0).max(80.0);

                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Develop")
                                        .font(theme::bold(18.0))
                                        .color(theme::text()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let hide = ui.add(egui::Button::new(
                                            RichText::new("Hide").size(12.0),
                                        ));
                                        if hide.on_hover_text("Hide develop panel").clicked() {
                                            collapse = true;
                                        }
                                        let reset = ui.add_enabled(
                                            !adj.is_default(),
                                            egui::Button::new(RichText::new("Reset").size(12.0)),
                                        );
                                        if reset.clicked() {
                                            adj.reset();
                                            changed = true;
                                        }
                                    },
                                );
                            });
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                let before = ui.add_enabled(
                                    can_export,
                                    egui::Button::selectable(
                                        show_original,
                                        RichText::new("Before").size(12.0),
                                    ),
                                );
                                if before.on_hover_text("Show the original preview").clicked()
                                    && !show_original
                                {
                                    before_toggle = Some(true);
                                }
                                let after = ui.add_enabled(
                                    can_export,
                                    egui::Button::selectable(
                                        !show_original,
                                        RichText::new("After").size(12.0),
                                    ),
                                );
                                if after.on_hover_text("Show the adjusted preview").clicked()
                                    && show_original
                                {
                                    before_toggle = Some(false);
                                }
                            });
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                let jpeg = ui.add_enabled(
                                    can_export,
                                    egui::Button::new(RichText::new("Save JPEG").size(12.0)),
                                );
                                if jpeg
                                    .on_hover_text(
                                        "Save the adjusted preview next to the original RAW file",
                                    )
                                    .clicked()
                                {
                                    export = Some(crate::raw_develop::ExportFormat::Jpeg);
                                }
                                let png = ui.add_enabled(
                                    can_export,
                                    egui::Button::new(RichText::new("Save PNG").size(12.0)),
                                );
                                if png
                                    .on_hover_text(
                                        "Save the adjusted preview next to the original RAW file",
                                    )
                                    .clicked()
                                {
                                    export = Some(crate::raw_develop::ExportFormat::Png);
                                }
                            });
                            if let Some(status) = status {
                                ui.add_space(4.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(status).size(11.5).color(theme::text_dim()),
                                    )
                                    .wrap(),
                                );
                            }
                            ui.add_space(6.0);

                            section_heading(ui, "White balance");
                            changed |= slider_row(
                                ui,
                                "Temp",
                                &mut adj.temperature,
                                -100.0..=100.0,
                                "",
                                0,
                                true,
                            );
                            changed |=
                                slider_row(ui, "Tint", &mut adj.tint, -100.0..=100.0, "", 0, true);

                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(8.0);
                            section_heading(ui, "Color");
                            changed |=
                                slider_row(ui, "Hue", &mut adj.hue, -180.0..=180.0, "°", 0, true);
                            changed |= slider_row(
                                ui,
                                "Saturation",
                                &mut adj.saturation,
                                -100.0..=100.0,
                                "",
                                0,
                                true,
                            );
                            changed |= slider_row(
                                ui,
                                "Vibrance",
                                &mut adj.vibrance,
                                -100.0..=100.0,
                                "",
                                0,
                                true,
                            );

                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(8.0);
                            section_heading(ui, "Light");
                            changed |= slider_row(
                                ui,
                                "Exposure",
                                &mut adj.exposure,
                                -2.0..=2.0,
                                " EV",
                                2,
                                true,
                            );
                            changed |= slider_row(
                                ui,
                                "Contrast",
                                &mut adj.contrast,
                                -100.0..=100.0,
                                "",
                                0,
                                true,
                            );
                            changed |= slider_row(
                                ui,
                                "Highlights",
                                &mut adj.highlights,
                                -100.0..=100.0,
                                "",
                                0,
                                true,
                            );
                            changed |= slider_row(
                                ui,
                                "Shadows",
                                &mut adj.shadows,
                                -100.0..=100.0,
                                "",
                                0,
                                true,
                            );
                            changed |= slider_row(
                                ui,
                                "Whites",
                                &mut adj.whites,
                                -100.0..=100.0,
                                "",
                                0,
                                true,
                            );
                            changed |= slider_row(
                                ui,
                                "Blacks",
                                &mut adj.blacks,
                                -100.0..=100.0,
                                "",
                                0,
                                true,
                            );
                            ui.add_space(16.0);
                        });
                    });
                });
        },
    );
    RawPanelResult {
        changed,
        export,
        before_toggle,
        collapse,
    }
}

fn slider_row(
    ui: &mut Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    suffix: &str,
    decimals: usize,
    signed: bool,
) -> bool {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(12.5).color(theme::text()));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let text = if decimals == 0 {
                let v = value.round() as i32;
                if signed {
                    format!("{v:+}{suffix}")
                } else {
                    format!("{v}{suffix}")
                }
            } else if signed {
                format!("{:+.*}{suffix}", decimals, *value)
            } else {
                format!("{:.*}{suffix}", decimals, *value)
            };
            ui.label(RichText::new(text).size(12.0).color(theme::text_dim()));
        });
    });
    let response = ui
        .scope(|ui| {
            theme::style_slider(ui);
            ui.add(egui::Slider::new(value, range).show_value(false))
        })
        .inner;
    ui.add_space(2.0);
    response.changed()
}

#[allow(clippy::too_many_arguments)]
fn show_info_panel(
    app: &mut BunneryApp,
    ctx: &egui::Context,
    ui: &mut Ui,
    rect: Rect,
    photo: &crate::model::Photo,
    exif: Option<&crate::exif_info::ExifInfo>,
    exif_loading: bool,
    location: Option<crate::location::GeoPoint>,
) -> bool {
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, CornerRadius::ZERO, theme::panel());
    painter.line_segment(
        [rect.left_top(), rect.left_bottom()],
        Stroke::new(1.0, theme::separator()),
    );

    let mut collapse = false;
    ui.scope_builder(
        egui::UiBuilder::new().id_salt("viewer_info").max_rect(rect),
        |ui| {
            egui::ScrollArea::vertical()
                .id_salt("viewer_info_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.add_space(16.0);
                        ui.vertical(|ui| {
                            ui.set_width((rect.width() - 32.0).max(120.0));
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Info")
                                        .font(theme::bold(18.0))
                                        .color(theme::text()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let hide = ui.add(egui::Button::new(
                                            RichText::new("Hide").size(12.0),
                                        ));
                                        if hide.on_hover_text("Hide info panel").clicked() {
                                            collapse = true;
                                        }
                                    },
                                );
                            });
                            ui.add_space(8.0);

                            section_heading(ui, "File");
                            let mut file_rows: Vec<(&str, String)> =
                                vec![("Name", photo.file_name().into_owned())];
                            if let Some(parent) = photo.path.parent() {
                                file_rows.push(("Folder", parent.display().to_string()));
                            }
                            file_rows.push(("Type", file_type_label(photo)));
                            if photo.width > 0 && photo.height > 0 {
                                file_rows.push((
                                    "Dimensions",
                                    format!("{} × {} px", photo.width, photo.height),
                                ));
                            }
                            if photo.size > 0 {
                                file_rows.push(("Size", util::format_bytes(photo.size)));
                            }
                            if photo.date_modified > 0 {
                                file_rows.push((
                                    "Modified",
                                    util::full_datetime_label(photo.date_modified),
                                ));
                            }
                            info_grid(ui, "viewer_file_info", &file_rows);

                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(8.0);
                            section_heading(ui, "EXIF");
                            match exif {
                                Some(info) if !info.is_empty() => {
                                    let mut rows: Vec<(&str, String)> = Vec::new();
                                    if let Some(value) = &info.date_taken {
                                        rows.push(("Captured", value.clone()));
                                    }
                                    if let Some(value) = &info.camera {
                                        rows.push(("Camera", value.clone()));
                                    }
                                    if let Some(value) = &info.lens {
                                        rows.push(("Lens", value.clone()));
                                    }
                                    if let Some(value) = &info.exposure {
                                        rows.push(("Exposure", value.clone()));
                                    }
                                    if let Some(value) = &info.aperture {
                                        rows.push(("Aperture", value.clone()));
                                    }
                                    if let Some(value) = &info.iso {
                                        rows.push(("ISO", value.clone()));
                                    }
                                    if let Some(value) = &info.focal_length {
                                        rows.push(("Focal length", value.clone()));
                                    }
                                    if let Some(value) = &info.exposure_bias {
                                        rows.push(("Exposure bias", value.clone()));
                                    }
                                    if let Some(value) = &info.flash {
                                        rows.push(("Flash", value.clone()));
                                    }
                                    if let Some(value) = &info.white_balance {
                                        rows.push(("White balance", value.clone()));
                                    }
                                    if let Some(value) = &info.software {
                                        rows.push(("Software", value.clone()));
                                    }
                                    if let Some(value) = &info.artist {
                                        rows.push(("Artist", value.clone()));
                                    }
                                    if let Some(value) = &info.copyright {
                                        rows.push(("Copyright", value.clone()));
                                    }
                                    info_grid(ui, "viewer_exif_info", &rows);
                                }
                                Some(_) => {
                                    ui.label(
                                        RichText::new("No EXIF data found.")
                                            .size(12.5)
                                            .color(theme::text_dim()),
                                    );
                                }
                                None if exif_loading => {
                                    ui.label(
                                        RichText::new("Reading EXIF…")
                                            .size(12.5)
                                            .color(theme::text_dim()),
                                    );
                                }
                                None => {
                                    ui.label(
                                        RichText::new("No EXIF data found.")
                                            .size(12.5)
                                            .color(theme::text_dim()),
                                    );
                                }
                            }

                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(8.0);
                            section_heading(ui, "Location");
                            if let Some(point) = location {
                                let (map_rect, _) = ui.allocate_exact_size(
                                    vec2(ui.available_width(), 160.0),
                                    Sense::hover(),
                                );
                                crate::map::show_mini_map(app, ctx, ui, map_rect, point);
                                ui.add_space(8.0);
                                let rows = [(
                                    "Coordinates",
                                    format!("{:.5}, {:.5}", point.lat, point.lon),
                                )];
                                info_grid(ui, "viewer_location_info", &rows);
                            } else {
                                ui.label(
                                    RichText::new("No location data.")
                                        .size(12.5)
                                        .color(theme::text_dim()),
                                );
                            }
                            ui.add_space(16.0);
                        });
                    });
                });
        },
    );
    collapse
}

fn section_heading(ui: &mut Ui, title: &str) {
    ui.label(
        RichText::new(title)
            .font(theme::bold(12.5))
            .color(theme::text_dim()),
    );
    ui.add_space(3.0);
}

fn info_grid(ui: &mut Ui, id: &str, rows: &[(&str, String)]) {
    ui.push_id(id, |ui| {
        for (label, value) in rows {
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    vec2(88.0, 0.0),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.label(RichText::new(*label).size(12.0).color(theme::text_dim()));
                    },
                );
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width().max(80.0));
                    ui.add(
                        egui::Label::new(RichText::new(value).size(12.5).color(theme::text()))
                            .wrap(),
                    );
                });
            });
            ui.add_space(4.0);
        }
    });
}

fn file_type_label(photo: &crate::model::Photo) -> String {
    photo
        .path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_uppercase())
        .unwrap_or_else(|| "File".to_string())
}

fn draw_spinner(painter: &egui::Painter, rect: Rect, time: f64) {
    let center = rect.center();
    let radius = rect.width() * 0.5;
    painter.circle_stroke(center, radius, Stroke::new(3.0, theme::separator()));
    let start = (time * 4.5) as f32;
    let sweep = std::f32::consts::TAU * 0.72;
    let segments = 24;
    let mut points = Vec::with_capacity(segments + 1);
    for k in 0..=segments {
        let angle = start + sweep * (k as f32 / segments as f32);
        points.push(center + Vec2::angled(angle) * radius);
    }
    painter.add(egui::Shape::line(points, Stroke::new(3.0, theme::accent())));
}

use std::time::Duration;

use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontId, Id, Rect, Sense, Stroke, Ui, Vec2, pos2,
    vec2,
};

use crate::app::{BunneryApp, VideoClickFeedback, ViewerItem};
use crate::ui::{icons, theme};
use crate::util;

#[derive(Clone, Copy)]
enum Action {
    None,
    Close,
    Prev,
    Next,
    ToggleFavorite,
    OpenLocation,
}

#[derive(Clone, Copy, Default)]
struct Keys {
    esc: bool,
    space: bool,
    left: bool,
    right: bool,
    up: bool,
    down: bool,
    mute: bool,
    fullscreen: bool,
    favorite: bool,
    info: bool,
    ctrl: bool,
}

const HIDE_DELAY: f64 = 2.5;
const BOTTOM_H: f32 = 132.0;
const TOP_H: f32 = 64.0;

fn orange() -> Color32 {
    Color32::from_rgb(255, 140, 50)
}

fn magenta() -> Color32 {
    Color32::from_rgb(210, 70, 165)
}

fn white(alpha: u8) -> Color32 {
    Color32::from_white_alpha(alpha)
}

pub fn show(app: &mut BunneryApp, root: &mut Ui) {
    let ctx = root.ctx().clone();
    let now = ctx.input(|i| i.time);
    let (input_activity, pointer_gone, pointer_pos, any_click) = ctx.input(|i| {
        let gone = i
            .events
            .iter()
            .any(|e| matches!(e, egui::Event::PointerGone));
        let active = i.events.iter().any(|e| {
            matches!(
                e,
                egui::Event::PointerMoved(_)
                    | egui::Event::PointerButton { .. }
                    | egui::Event::MouseWheel { .. }
                    | egui::Event::Key { .. }
            )
        });
        (active, gone, i.pointer.hover_pos(), i.pointer.any_click())
    });
    let keys = ctx.input(|i| Keys {
        esc: i.key_pressed(egui::Key::Escape),
        space: i.key_pressed(egui::Key::Space),
        left: i.key_pressed(egui::Key::ArrowLeft),
        right: i.key_pressed(egui::Key::ArrowRight),
        up: i.key_pressed(egui::Key::ArrowUp),
        down: i.key_pressed(egui::Key::ArrowDown),
        mute: i.key_pressed(egui::Key::M),
        fullscreen: i.key_pressed(egui::Key::F11),
        favorite: i.key_pressed(egui::Key::F),
        info: i.key_pressed(egui::Key::I),
        ctrl: i.modifiers.ctrl || i.modifiers.command,
    });
    let wants_keyboard = ctx.egui_wants_keyboard_input();

    let (video_index, controls_were_visible) = {
        let Some(viewer) = app.video_viewer.as_mut() else {
            return;
        };
        let controls_were_visible = !pointer_gone
            && ((now - viewer.last_activity) < HIDE_DELAY
                || viewer.menu_open
                || viewer.show_info
                || viewer.seek_dragging
                || viewer.volume_dragging);
        if input_activity {
            viewer.last_activity = now;
        } else if pointer_gone {
            viewer.last_activity = now - HIDE_DELAY - 1.0;
        }
        let video_index = match viewer.nav.current_clamped() {
            Some(ViewerItem::Video(index)) => Some(index),
            _ => None,
        };
        (video_index, controls_were_visible)
    };
    let Some(video_index) = video_index else {
        app.close_video_viewer(&ctx);
        return;
    };
    let (
        position,
        total,
        status,
        texture,
        mut fullscreen,
        mut shuffle,
        mut repeat,
        last_activity,
        mut menu_open,
        mut show_info,
        mut seek_dragging,
        mut volume_dragging,
        mut click_feedback,
        mut swipe,
        mut slide,
    ) = {
        let Some(viewer) = app.video_viewer.as_ref() else {
            return;
        };
        (
            viewer.nav.pos,
            viewer.nav.playlist.len(),
            viewer.status.clone(),
            viewer
                .texture
                .as_ref()
                .map(|texture| (texture.id(), texture.resolution())),
            viewer.fullscreen,
            viewer.shuffle,
            viewer.repeat,
            viewer.last_activity,
            viewer.menu_open,
            viewer.show_info,
            viewer.seek_dragging,
            viewer.volume_dragging,
            viewer.click_feedback,
            viewer.nav.swipe,
            viewer.nav.slide,
        )
    };
    let Some(video) = app.videos.get(video_index).cloned() else {
        app.close_video_viewer(&ctx);
        return;
    };
    let favorite = app.rating_of(&video) == crate::rating::Rating::Favorite;
    let can_play = status.error.is_none();

    let screen = root.max_rect();
    let (slide_x, slide_repaint) = slide.update(now, screen.width(), texture.is_some());
    if slide_repaint {
        ctx.request_repaint();
    }
    let bottom_rect =
        Rect::from_min_max(pos2(screen.left(), screen.bottom() - BOTTOM_H), screen.max);
    let top_rect = Rect::from_min_max(screen.min, pos2(screen.right(), screen.top() + TOP_H));
    let row_y = screen.bottom() - 38.0;
    let more_rect = Rect::from_center_size(pos2(screen.right() - 34.0, row_y), Vec2::splat(36.0));
    let fullscreen_rect =
        Rect::from_center_size(pos2(screen.right() - 78.0, row_y), Vec2::splat(36.0));
    let volume_rect =
        Rect::from_center_size(pos2(screen.right() - 122.0, row_y), Vec2::splat(36.0));
    let menu_w = 214.0;
    let menu_row_h = 36.0;
    let menu_h = menu_row_h * 2.0 + 12.0;
    let menu_rect = Rect::from_min_size(
        pos2(more_rect.right() - menu_w, more_rect.top() - menu_h - 10.0),
        vec2(menu_w, menu_h),
    );
    let info_rect = Rect::from_min_size(
        pos2(
            (screen.right() - 346.0).max(screen.left() + 12.0),
            screen.top() + TOP_H + 8.0,
        ),
        vec2(330.0, 326.0),
    );
    let volume_panel = Rect::from_min_size(
        pos2(
            (volume_rect.center().x - 96.0).clamp(screen.left() + 12.0, screen.right() - 162.0),
            volume_rect.top() - 50.0,
        ),
        vec2(150.0, 42.0),
    );

    let pointer_in_chrome = pointer_pos.is_some_and(|p| {
        bottom_rect.contains(p)
            || top_rect.contains(p)
            || volume_rect.contains(p)
            || volume_panel.contains(p)
            || (menu_open && menu_rect.contains(p))
            || (show_info && info_rect.contains(p))
    });
    let timed_visible = (now - last_activity) < HIDE_DELAY;
    let controls_visible = menu_open
        || show_info
        || seek_dragging
        || volume_dragging
        || timed_visible
        || (pointer_in_chrome && !pointer_gone);

    if !controls_visible && pointer_pos.is_some() {
        ctx.set_cursor_icon(CursorIcon::None);
    }

    let mut action = Action::None;
    let mut toggle_play = false;
    let mut seek_to: Option<u64> = None;
    let mut set_volume: Option<f32> = None;
    let mut unmute = false;
    let mut toggle_mute = false;

    if !wants_keyboard {
        if keys.esc {
            if menu_open {
                menu_open = false;
            } else if show_info {
                show_info = false;
            } else if fullscreen {
                fullscreen = false;
            } else {
                action = Action::Close;
            }
        } else {
            if keys.space && can_play {
                toggle_play = true;
            }
            if keys.left {
                if keys.ctrl {
                    action = Action::Prev;
                } else if can_play {
                    seek_to = Some(status.position_ms.saturating_sub(10_000));
                }
            } else if keys.right {
                if keys.ctrl {
                    action = Action::Next;
                } else if can_play {
                    seek_to = Some(status.position_ms.saturating_add(30_000));
                }
            }
            if keys.up {
                set_volume = Some((status.volume + 0.05).min(1.0));
                unmute = true;
            } else if keys.down {
                set_volume = Some((status.volume - 0.05).max(0.0));
            }
            if keys.mute {
                toggle_mute = true;
            }
            if keys.fullscreen {
                fullscreen = !fullscreen;
            }
            if keys.favorite {
                action = Action::ToggleFavorite;
            }
            if keys.ctrl && keys.info {
                show_info = !show_info;
                if show_info {
                    menu_open = false;
                }
            }
        }
    }

    let menu_was_open = menu_open;
    let mut menu_closed_by_outside = false;
    if menu_open
        && any_click
        && !pointer_pos.is_some_and(|p| menu_rect.contains(p) || more_rect.contains(p))
    {
        menu_open = false;
        menu_closed_by_outside = true;
    }

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE.fill(theme::viewer_bg()))
        .show(root, |ui| {
            let painter = ui.painter().with_clip_rect(screen);

            // Video picture fills the window; the controls sit over it.
            let content_center = screen.center() + vec2(slide_x, 0.0);
            if let Some(error) = status.error.as_deref() {
                let icon_rect =
                    Rect::from_center_size(content_center - vec2(0.0, 30.0), Vec2::splat(54.0));
                icons::film(&painter, icon_rect, theme::text_dim().gamma_multiply(0.6));
                let text_width = (screen.width() - 140.0).clamp(160.0, 520.0);
                let galley = painter.layout(
                    error.to_string(),
                    theme::bold(16.0),
                    theme::text(),
                    text_width,
                );
                let size = galley.size();
                let top = content_center.y - 4.0;
                painter.galley(
                    pos2(content_center.x - size.x * 0.5, top),
                    galley,
                    theme::text(),
                );
                painter.text(
                    pos2(content_center.x, top + size.y + 16.0),
                    Align2::CENTER_CENTER,
                    video.file_name(),
                    FontId::proportional(13.0),
                    theme::text_dim(),
                );
            } else if let Some((texture_id, texture_size)) = texture {
                let image_w = texture_size[0].max(1) as f32;
                let image_h = texture_size[1].max(1) as f32;
                let scale = (screen.width() / image_w)
                    .min(screen.height() / image_h)
                    .max(0.01);
                let drawn = Vec2::new(image_w * scale, image_h * scale);
                let dest =
                    Rect::from_center_size(screen.center(), drawn).translate(vec2(slide_x, 0.0));
                painter.image(
                    texture_id,
                    dest,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                let spinner_rect =
                    Rect::from_center_size(content_center - vec2(0.0, 14.0), Vec2::splat(36.0));
                draw_spinner(&painter, spinner_rect, ctx.input(|i| i.time));
                painter.text(
                    content_center + vec2(0.0, 34.0),
                    Align2::CENTER_CENTER,
                    "Opening video…",
                    FontId::proportional(14.0),
                    theme::text_dim(),
                );
            }

            // Clicking the picture still plays or pauses. The stage does not
            // overlap the top or bottom controls, so their clicks never reach it.
            let stage_rect = if controls_visible {
                Rect::from_min_max(
                    pos2(screen.left(), top_rect.bottom()),
                    pos2(screen.right(), bottom_rect.top()),
                )
            } else {
                screen
            };
            let stage_response = ui.interact(
                stage_rect,
                Id::unique("video_viewer_stage"),
                Sense::click_and_drag(),
            );
            let swipe_area = if controls_visible && controls_were_visible {
                stage_rect
            } else {
                screen
            };
            let mut blocked = [info_rect; 2];
            let mut blocked_len = 0;
            if show_info {
                blocked[blocked_len] = info_rect;
                blocked_len += 1;
            }
            if menu_was_open || menu_open {
                blocked[blocked_len] = menu_rect;
                blocked_len += 1;
            }
            let swipe_update = swipe.update(
                &ctx,
                swipe_area,
                &blocked[..blocked_len],
                true,
                &stage_response,
            );
            if swipe_update.step != 0 && matches!(action, Action::None) {
                action = if swipe_update.step > 0 {
                    Action::Next
                } else {
                    Action::Prev
                };
            }
            let click_pos = stage_response.interact_pointer_pos().or(pointer_pos);
            let click_over_overlay = click_pos.is_some_and(|p| {
                (menu_was_open && menu_rect.contains(p)) || (show_info && info_rect.contains(p))
            });
            let stage_clicked = stage_response.clicked()
                && !click_over_overlay
                && !menu_was_open
                && !menu_closed_by_outside;
            if stage_clicked && can_play {
                toggle_play = true;
            }

            // Animated play/pause button over a dark tinted background.
            if let Some(feedback) = click_feedback {
                let elapsed = (now - feedback.started) as f32;
                let duration = 0.62f32;
                if elapsed >= duration {
                    click_feedback = None;
                } else if elapsed >= 0.0 {
                    let t = (elapsed / duration).clamp(0.0, 1.0);
                    let fade_in = (elapsed / 0.05).min(1.0);
                    let fade_out = ((duration - elapsed) / 0.28).clamp(0.0, 1.0);
                    let alpha = (fade_in * fade_out).clamp(0.0, 1.0);
                    let pop = 1.0 - (1.0 - (t / 0.35).min(1.0)).powi(3);
                    let scale = 0.78 + 0.22 * pop;
                    painter.rect_filled(
                        screen,
                        CornerRadius::ZERO,
                        Color32::from_black_alpha((80.0 * alpha) as u8),
                    );
                    let center = screen.center();
                    let radius = 54.0 * scale;
                    painter.circle_filled(
                        center + vec2(0.0, 3.0),
                        radius,
                        Color32::from_black_alpha((80.0 * alpha) as u8),
                    );
                    painter.circle_filled(
                        center,
                        radius,
                        Color32::from_rgba_unmultiplied(20, 20, 22, (205.0 * alpha) as u8),
                    );
                    painter.circle_stroke(
                        center,
                        radius,
                        Stroke::new(
                            2.5,
                            Color32::from_rgba_unmultiplied(255, 255, 255, (205.0 * alpha) as u8),
                        ),
                    );
                    let icon_rect = Rect::from_center_size(center, Vec2::splat(64.0 * scale));
                    let icon_color = Color32::from_white_alpha((245.0 * alpha) as u8);
                    if feedback.show_pause {
                        draw_pause(&painter, icon_rect, icon_color);
                    } else {
                        draw_play(&painter, icon_rect, icon_color);
                    }
                }
            }

            if !controls_visible {
                return;
            }

            // Top bar: back and favorite, over a soft dark gradient.
            draw_vertical_gradient(
                &painter,
                top_rect,
                Color32::from_black_alpha(130),
                Color32::from_black_alpha(0),
                12,
            );
            let back_rect = Rect::from_center_size(
                pos2(top_rect.left() + 34.0, top_rect.center().y),
                Vec2::splat(38.0),
            );
            if overlay_button(
                ui,
                back_rect,
                ("video_back", 0u8),
                "Back (Esc)",
                true,
                false,
                |p, r, c| icons::arrow_left(p, r.shrink(10.0), c),
            ) {
                action = Action::Close;
            }
            let star_rect = Rect::from_center_size(
                pos2(top_rect.right() - 36.0, top_rect.center().y),
                Vec2::splat(36.0),
            );
            let star_tip = if favorite {
                "Remove from favorites (F)"
            } else {
                "Add to favorites (F)"
            };
            if overlay_button(
                ui,
                star_rect,
                ("video_viewer_fav", 0u8),
                star_tip,
                true,
                false,
                |p, r, c| {
                    icons::star(
                        p,
                        r.shrink(9.0),
                        if favorite { theme::favorite_color() } else { c },
                        favorite,
                    )
                },
            ) {
                action = Action::ToggleFavorite;
            }

            // Bottom bar: a dark gradient with the timeline, title, transport
            // controls and volume/fullscreen menu, like the Windows player.
            draw_vertical_gradient(
                &painter,
                bottom_rect,
                Color32::from_black_alpha(0),
                Color32::from_rgba_unmultiplied(10, 10, 12, 232),
                18,
            );

            let track_left = screen.left() + 28.0;
            let track_right = screen.right() - 28.0;
            let track_y = bottom_rect.top() + 47.0;
            let time_y = bottom_rect.top() + 23.0;
            let duration = status.duration_ms;
            let duration_f = duration.max(1) as f32;
            let track = Rect::from_min_max(
                pos2(track_left, track_y - 2.0),
                pos2(track_right.max(track_left + 20.0), track_y + 2.0),
            );
            let hit = Rect::from_min_max(
                pos2(track_left - 8.0, track_y - 15.0),
                pos2(track.right() + 8.0, track_y + 15.0),
            );
            let seek_response =
                ui.interact(hit, Id::unique("video_seek_bar"), Sense::click_and_drag());
            let mut preview: Option<u64> = None;
            if duration > 0
                && (seek_response.dragged() || seek_response.clicked())
                && (seek_response.hovered() || seek_response.dragged())
                && let Some(pointer) = seek_response.interact_pointer_pos()
            {
                let fraction =
                    ((pointer.x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0);
                let ms = (fraction * duration as f32).round() as u64;
                preview = Some(ms);
                if seek_response.drag_stopped() || seek_response.clicked() {
                    seek_to = Some(ms);
                }
            }
            seek_dragging = seek_response.dragged();
            let shown_position = preview.unwrap_or(status.position_ms);
            let fraction = if duration > 0 {
                (shown_position as f32 / duration_f).clamp(0.0, 1.0)
            } else {
                0.0
            };

            painter.text(
                pos2(track_left, time_y),
                Align2::LEFT_CENTER,
                format_time(shown_position),
                FontId::proportional(12.5),
                white(235),
            );
            painter.text(
                pos2(track_right, time_y),
                Align2::RIGHT_CENTER,
                format_time(duration),
                FontId::proportional(12.5),
                white(190),
            );
            painter.rect_filled(track, CornerRadius::same(2), white(70));
            let filled = Rect::from_min_max(
                track.min,
                pos2(track.left() + track.width() * fraction, track.max.y),
            );
            if fraction > 0.0 {
                painter.rect_filled(filled, CornerRadius::same(2), orange());
            }
            let handle = pos2(track.left() + track.width() * fraction, track_y);
            let handle_hot = seek_response.hovered() || seek_response.dragged();
            if handle_hot {
                ctx.set_cursor_icon(CursorIcon::PointingHand);
            }
            let handle_radius = if handle_hot { 7.5 } else { 6.5 };
            painter.circle_filled(handle, handle_radius, white(255));
            painter.circle_filled(handle, handle_radius - 2.0, orange());

            // File name at the left of the transport row.
            let center_x = screen.center().x;
            let title_left = screen.left() + 28.0;
            let title_right = (center_x - 182.0).max(title_left + 10.0);
            let title_painter = painter.with_clip_rect(Rect::from_min_max(
                pos2(title_left, bottom_rect.top() + 64.0),
                pos2(title_right, screen.bottom()),
            ));
            title_painter.text(
                pos2(title_left, row_y),
                Align2::LEFT_CENTER,
                video.file_name(),
                theme::bold(14.0),
                white(240),
            );

            // Center transport cluster.
            let can_prev = position > 0 || repeat || (shuffle && total > 1);
            let can_next = position + 1 < total || repeat || (shuffle && total > 1);

            let shuffle_rect =
                Rect::from_center_size(pos2(center_x - 158.0, row_y), Vec2::splat(34.0));
            if overlay_button(
                ui,
                shuffle_rect,
                ("video_shuffle", 0u8),
                if shuffle { "Shuffle: on" } else { "Shuffle" },
                total > 1,
                shuffle,
                |p, r, c| draw_shuffle(p, r.shrink(9.0), if shuffle { orange() } else { c }),
            ) {
                shuffle = !shuffle;
            }

            let prev_rect =
                Rect::from_center_size(pos2(center_x - 116.0, row_y), Vec2::splat(36.0));
            if overlay_button(
                ui,
                prev_rect,
                ("video_prev", 0u8),
                "Previous item (Ctrl+Left)",
                can_prev,
                false,
                |p, r, c| draw_prev_next(p, r.shrink(10.0), c, false),
            ) {
                action = Action::Prev;
            }

            let rewind_rect =
                Rect::from_center_size(pos2(center_x - 70.0, row_y), Vec2::splat(42.0));
            if overlay_button(
                ui,
                rewind_rect,
                ("video_rewind", 0u8),
                "Back 10 seconds (Left arrow)",
                can_play,
                false,
                |p, r, c| draw_skip(p, r.shrink(7.0), c, false, "10"),
            ) {
                seek_to = Some(status.position_ms.saturating_sub(10_000));
            }

            let play_rect = Rect::from_center_size(pos2(center_x, row_y), Vec2::splat(54.0));
            let play_sense = if can_play {
                Sense::click()
            } else {
                Sense::hover()
            };
            let play_response = ui.interact(play_rect, Id::unique("video_play_pause"), play_sense);
            let play_hovered = can_play && play_response.hovered();
            let play_center = play_rect.center();
            painter.circle_filled(
                play_center,
                play_rect.width() * 0.5,
                if play_hovered {
                    Color32::from_rgba_unmultiplied(44, 44, 48, 230)
                } else {
                    Color32::from_rgba_unmultiplied(20, 20, 22, 190)
                },
            );
            let ring_radius = play_rect.width() * 0.5 - 2.5;
            let ring_color = if can_play { orange() } else { white(90) };
            painter.circle_stroke(play_center, ring_radius, Stroke::new(3.0, ring_color));
            if can_play {
                let mut arc = Vec::with_capacity(18);
                for k in 0..=16 {
                    let angle = std::f32::consts::PI * (0.56 + 0.44 * k as f32 / 16.0);
                    arc.push(play_center + Vec2::angled(angle) * ring_radius);
                }
                painter.add(egui::Shape::line(arc, Stroke::new(3.0, magenta())));
            }
            let icon_color = if can_play { Color32::WHITE } else { white(100) };
            if status.playing && !status.ended {
                draw_pause(&painter, play_rect.shrink(17.0), icon_color);
            } else {
                draw_play(&painter, play_rect.shrink(15.0), icon_color);
            }
            if play_hovered {
                ctx.set_cursor_icon(CursorIcon::PointingHand);
            }
            let play_tip = if status.ended {
                "Play again (Space)"
            } else if status.playing {
                "Pause (Space)"
            } else {
                "Play (Space)"
            };
            let play_clicked = can_play && play_response.clicked();
            if play_hovered {
                play_response.on_hover_text(play_tip);
            }
            if play_clicked {
                toggle_play = true;
            }

            let forward_rect =
                Rect::from_center_size(pos2(center_x + 70.0, row_y), Vec2::splat(42.0));
            if overlay_button(
                ui,
                forward_rect,
                ("video_forward", 0u8),
                "Forward 30 seconds (Right arrow)",
                can_play,
                false,
                |p, r, c| draw_skip(p, r.shrink(7.0), c, true, "30"),
            ) {
                seek_to = Some(status.position_ms.saturating_add(30_000));
            }

            let next_rect =
                Rect::from_center_size(pos2(center_x + 116.0, row_y), Vec2::splat(36.0));
            if overlay_button(
                ui,
                next_rect,
                ("video_next", 0u8),
                "Next item (Ctrl+Right)",
                can_next,
                false,
                |p, r, c| draw_prev_next(p, r.shrink(10.0), c, true),
            ) {
                action = Action::Next;
            }

            let repeat_rect =
                Rect::from_center_size(pos2(center_x + 158.0, row_y), Vec2::splat(34.0));
            if overlay_button(
                ui,
                repeat_rect,
                ("video_repeat", 0u8),
                if repeat { "Repeat: on" } else { "Repeat" },
                true,
                repeat,
                |p, r, c| draw_repeat(p, r.shrink(9.0), if repeat { orange() } else { c }),
            ) {
                repeat = !repeat;
            }

            // Right cluster: volume, full screen and more options.
            let volume_tip = if status.muted {
                "Unmute (M)"
            } else {
                "Mute (M)"
            };
            if overlay_button(
                ui,
                volume_rect,
                ("video_volume", 0u8),
                volume_tip,
                true,
                status.muted,
                |p, r, c| draw_speaker(p, r.shrink(9.0), c, status.muted, status.volume > 0.001),
            ) {
                toggle_mute = true;
            }

            if overlay_button(
                ui,
                fullscreen_rect,
                ("video_fullscreen", 0u8),
                if fullscreen {
                    "Exit full screen (F11)"
                } else {
                    "Full screen (F11)"
                },
                true,
                false,
                |p, r, c| draw_fullscreen(p, r.shrink(10.0), c, fullscreen),
            ) {
                fullscreen = !fullscreen;
            }

            if overlay_button(
                ui,
                more_rect,
                ("video_more", 0u8),
                "More options",
                true,
                menu_open,
                draw_more,
            ) {
                menu_open = !menu_open;
            }

            // Volume slider appears when the pointer is near the volume button.
            let volume_hovered = pointer_pos
                .is_some_and(|p| volume_rect.expand(3.0).contains(p) || volume_panel.contains(p));
            if volume_hovered || volume_dragging {
                painter.rect_filled(
                    volume_panel.translate(vec2(0.0, 3.0)),
                    CornerRadius::same(8),
                    Color32::from_black_alpha(90),
                );
                painter.rect_filled(
                    volume_panel,
                    CornerRadius::same(8),
                    Color32::from_rgba_unmultiplied(32, 32, 36, 245),
                );
                painter.rect_stroke(
                    volume_panel,
                    CornerRadius::same(8),
                    Stroke::new(1.0, white(32)),
                    egui::StrokeKind::Inside,
                );
                let slider_left = volume_panel.left() + 14.0;
                let slider_right = volume_panel.right() - 48.0;
                let slider_rect = Rect::from_min_max(
                    pos2(slider_left, volume_panel.center().y - 2.0),
                    pos2(slider_right, volume_panel.center().y + 2.0),
                );
                let slider_hit = Rect::from_min_max(
                    pos2(slider_left - 6.0, volume_panel.top() + 4.0),
                    pos2(slider_right + 6.0, volume_panel.bottom() - 4.0),
                );
                let slider_response = ui.interact(
                    slider_hit,
                    Id::unique("video_volume_slider"),
                    Sense::click_and_drag(),
                );
                let shown_volume = if status.muted { 0.0 } else { status.volume };
                if (slider_response.dragged() || slider_response.clicked())
                    && (slider_response.hovered() || slider_response.dragged())
                    && let Some(pointer) = slider_response.interact_pointer_pos()
                {
                    let value = ((pointer.x - slider_left) / (slider_right - slider_left).max(1.0))
                        .clamp(0.0, 1.0);
                    set_volume = Some(value);
                    unmute = true;
                }
                if slider_response.dragged() {
                    volume_dragging = true;
                }
                if slider_response.drag_stopped() || slider_response.clicked() {
                    volume_dragging = false;
                }
                if slider_response.hovered() || slider_response.dragged() {
                    ctx.set_cursor_icon(CursorIcon::PointingHand);
                }
                painter.rect_filled(slider_rect, CornerRadius::same(2), white(75));
                let filled_end = pos2(
                    slider_rect.left() + slider_rect.width() * shown_volume,
                    slider_rect.max.y,
                );
                if shown_volume > 0.0 {
                    painter.rect_filled(
                        Rect::from_min_max(slider_rect.min, filled_end),
                        CornerRadius::same(2),
                        orange(),
                    );
                }
                let handle = pos2(
                    slider_rect.left() + slider_rect.width() * shown_volume,
                    slider_rect.center().y,
                );
                painter.circle_filled(handle, 6.0, Color32::WHITE);
                let value_label = if status.muted {
                    "Muted".to_string()
                } else {
                    format!("{}%", (status.volume * 100.0).round() as i32)
                };
                painter.text(
                    pos2(volume_panel.right() - 12.0, volume_panel.center().y),
                    Align2::RIGHT_CENTER,
                    value_label,
                    FontId::proportional(11.0),
                    white(220),
                );
            }

            // More menu.
            if menu_open {
                painter.rect_filled(
                    menu_rect.translate(vec2(0.0, 4.0)),
                    CornerRadius::same(9),
                    Color32::from_black_alpha(95),
                );
                painter.rect_filled(
                    menu_rect,
                    CornerRadius::same(9),
                    Color32::from_rgba_unmultiplied(32, 32, 38, 250),
                );
                painter.rect_stroke(
                    menu_rect,
                    CornerRadius::same(9),
                    Stroke::new(1.0, white(34)),
                    egui::StrokeKind::Inside,
                );
                let items = ["Properties", "Open file location"];
                let inner = menu_rect.shrink2(vec2(6.0, 6.0));
                for (index, label) in items.iter().enumerate() {
                    let row = Rect::from_min_size(
                        pos2(inner.left(), inner.top() + index as f32 * menu_row_h),
                        vec2(inner.width(), menu_row_h),
                    );
                    let response =
                        ui.interact(row, Id::unique(("video_menu_item", index)), Sense::click());
                    if response.hovered() {
                        painter.rect_filled(row, CornerRadius::same(6), white(24));
                        ctx.set_cursor_icon(CursorIcon::PointingHand);
                    }
                    painter.text(
                        pos2(row.left() + 14.0, row.center().y),
                        Align2::LEFT_CENTER,
                        *label,
                        FontId::proportional(13.5),
                        white(240),
                    );
                    if index == 0 {
                        painter.text(
                            pos2(row.right() - 14.0, row.center().y),
                            Align2::RIGHT_CENTER,
                            "Ctrl+I",
                            FontId::proportional(11.5),
                            white(140),
                        );
                    }
                    if response.clicked() {
                        if index == 0 {
                            show_info = true;
                        } else {
                            action = Action::OpenLocation;
                        }
                        menu_open = false;
                    }
                }
            }

            // File properties panel.
            if show_info {
                painter.rect_filled(
                    info_rect.translate(vec2(0.0, 4.0)),
                    CornerRadius::same(10),
                    Color32::from_black_alpha(95),
                );
                painter.rect_filled(
                    info_rect,
                    CornerRadius::same(10),
                    Color32::from_rgba_unmultiplied(28, 28, 33, 250),
                );
                painter.rect_stroke(
                    info_rect,
                    CornerRadius::same(10),
                    Stroke::new(1.0, white(34)),
                    egui::StrokeKind::Inside,
                );
                let info_painter = painter.with_clip_rect(info_rect);
                info_painter.text(
                    pos2(info_rect.left() + 18.0, info_rect.top() + 23.0),
                    Align2::LEFT_CENTER,
                    "Properties",
                    theme::bold(15.0),
                    white(245),
                );
                info_painter.line_segment(
                    [
                        pos2(info_rect.left() + 14.0, info_rect.top() + 44.0),
                        pos2(info_rect.right() - 14.0, info_rect.top() + 44.0),
                    ],
                    Stroke::new(1.0, white(26)),
                );
                let close_rect = Rect::from_center_size(
                    pos2(info_rect.right() - 24.0, info_rect.top() + 23.0),
                    Vec2::splat(28.0),
                );
                if overlay_button(
                    ui,
                    close_rect,
                    ("video_info_close", 0u8),
                    "Close",
                    true,
                    false,
                    |p, r, c| icons::close(p, r.shrink(8.0), c),
                ) {
                    show_info = false;
                }

                let dimensions = match texture {
                    Some((_, [w, h])) if w > 0 && h > 0 => format!("{w} × {h}"),
                    _ => "—".to_string(),
                };
                let folder = video
                    .path
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                let rows = [
                    ("Name".to_string(), video.file_name().to_string()),
                    ("Folder".to_string(), folder),
                    (
                        "Date".to_string(),
                        util::full_datetime_label(video.timeline_time()),
                    ),
                    (
                        "Size".to_string(),
                        if video.size > 0 {
                            util::format_bytes(video.size)
                        } else {
                            "—".to_string()
                        },
                    ),
                    ("Dimensions".to_string(), dimensions),
                    (
                        "Duration".to_string(),
                        if duration > 0 {
                            format_time(duration)
                        } else {
                            "—".to_string()
                        },
                    ),
                ];
                let label_x = info_rect.left() + 18.0;
                let value_x = info_rect.left() + 106.0;
                let value_width = (info_rect.width() - 124.0).max(60.0);
                let mut y = info_rect.top() + 58.0;
                for (label, value) in rows {
                    info_painter.text(
                        pos2(label_x, y + 8.0),
                        Align2::LEFT_CENTER,
                        label,
                        FontId::proportional(12.0),
                        white(145),
                    );
                    let galley = info_painter.layout(
                        value,
                        FontId::proportional(12.5),
                        white(238),
                        value_width,
                    );
                    let height = galley.size().y;
                    info_painter.galley(pos2(value_x, y), galley, white(238));
                    y += height.max(16.0) + 9.0;
                    if y > info_rect.bottom() - 14.0 {
                        break;
                    }
                }
            }
        });

    // Save viewer flags before acting on the video.
    if let Some(viewer) = app.video_viewer.as_mut() {
        viewer.shuffle = shuffle;
        viewer.repeat = repeat;
        viewer.menu_open = menu_open;
        viewer.show_info = show_info;
        viewer.seek_dragging = seek_dragging;
        viewer.volume_dragging = volume_dragging;
        viewer.click_feedback = click_feedback;
        viewer.nav.swipe = swipe;
        viewer.nav.slide = slide;
        if viewer.fullscreen != fullscreen {
            viewer.fullscreen = fullscreen;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(fullscreen));
        }
        if let Some(volume) = set_volume {
            viewer.player.set_volume(volume);
            if unmute {
                viewer.player.set_muted(false);
            }
        }
        if toggle_mute {
            viewer.player.toggle_muted();
        }
        if let Some(ms) = seek_to {
            viewer.player.seek(ms);
        }
        if toggle_play {
            viewer.click_feedback = Some(VideoClickFeedback {
                started: now,
                show_pause: status.playing && !status.ended,
            });
            viewer.player.toggle_play();
        }
    }

    match action {
        Action::None => {}
        Action::Close => app.close_video_viewer(&ctx),
        Action::Prev => app.step_video_viewer(&ctx, -1),
        Action::Next => app.step_video_viewer(&ctx, 1),
        Action::ToggleFavorite => app.toggle_video_favorite_current(),
        Action::OpenLocation => {
            if let Some(folder) = video.path.parent()
                && let Err(error) = util::open_with_default_app(folder)
            {
                crate::logging::info(format!("video: could not open folder: {error}"));
            }
        }
    }

    if controls_visible
        && timed_visible
        && !menu_open
        && !show_info
        && !seek_dragging
        && !volume_dragging
        && !pointer_in_chrome
    {
        let remaining = (last_activity + HIDE_DELAY - now).max(0.0);
        ctx.request_repaint_after(Duration::from_secs_f64(remaining + 0.01));
    }
}

fn draw_vertical_gradient(
    painter: &egui::Painter,
    rect: Rect,
    top: Color32,
    bottom: Color32,
    steps: usize,
) {
    let steps = steps.max(1);
    let strip_h = rect.height() / steps as f32;
    for index in 0..steps {
        let t0 = index as f32 / steps as f32;
        let t1 = (index + 1) as f32 / steps as f32;
        let color = lerp_color(top, bottom, (t0 + t1) * 0.5);
        let strip = Rect::from_min_max(
            pos2(rect.left(), rect.top() + strip_h * index as f32),
            pos2(rect.right(), rect.top() + strip_h * (index + 1) as f32),
        );
        painter.rect_filled(strip, CornerRadius::ZERO, color);
    }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_unmultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

fn rotate(v: Vec2, angle: f32) -> Vec2 {
    let (sin, cos) = angle.sin_cos();
    vec2(v.x * cos - v.y * sin, v.x * sin + v.y * cos)
}

fn overlay_button(
    ui: &Ui,
    rect: Rect,
    id: impl std::hash::Hash + std::fmt::Debug,
    tip: &str,
    enabled: bool,
    selected: bool,
    draw: impl FnOnce(&egui::Painter, Rect, Color32),
) -> bool {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.interact(rect, Id::unique(id), sense);
    let hovered = enabled && response.hovered();
    if hovered || selected {
        let radius = rect.width().min(rect.height()) * 0.5;
        ui.painter().circle_filled(
            rect.center(),
            radius,
            if hovered {
                Color32::from_white_alpha(30)
            } else {
                Color32::from_white_alpha(16)
            },
        );
    }
    let color = if !enabled {
        Color32::from_white_alpha(85)
    } else if hovered {
        Color32::WHITE
    } else {
        Color32::from_white_alpha(230)
    };
    draw(ui.painter(), rect, color);
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let clicked = enabled && response.clicked();
    if hovered && !tip.is_empty() {
        response.on_hover_text(tip);
    }
    clicked
}

fn draw_arrowhead(painter: &egui::Painter, tip: egui::Pos2, dir: Vec2, size: f32, color: Color32) {
    let dir = dir.normalized();
    let back = -dir;
    let stroke = Stroke::new(1.8, color);
    for sign in [-1.0f32, 1.0] {
        let v = rotate(back, sign * 0.65) * size;
        painter.line_segment([tip, tip + v], stroke);
    }
}

fn draw_play(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let points = vec![
        pos2(c.x - s * 0.34, c.y - s * 0.46),
        pos2(c.x - s * 0.34, c.y + s * 0.46),
        pos2(c.x + s * 0.46, c.y),
    ];
    painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
}

fn draw_pause(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let bar_w = (s * 0.24).max(2.0);
    let bar_h = s * 0.86;
    for offset in [-1.0f32, 1.0] {
        let center = pos2(c.x + offset * s * 0.22, c.y);
        let bar = Rect::from_center_size(center, vec2(bar_w, bar_h));
        painter.rect_filled(bar, CornerRadius::same(1), color);
    }
}

fn draw_prev_next(painter: &egui::Painter, rect: Rect, color: Color32, next: bool) {
    let c = rect.center();
    let w = rect.width();
    let h = rect.height();
    let bar = Stroke::new(2.0, color);
    if next {
        let points = vec![
            pos2(c.x - w * 0.32, c.y - h * 0.36),
            pos2(c.x - w * 0.32, c.y + h * 0.36),
            pos2(c.x + w * 0.14, c.y),
        ];
        painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
        painter.line_segment(
            [
                pos2(c.x + w * 0.34, c.y - h * 0.36),
                pos2(c.x + w * 0.34, c.y + h * 0.36),
            ],
            bar,
        );
    } else {
        let points = vec![
            pos2(c.x + w * 0.32, c.y - h * 0.36),
            pos2(c.x + w * 0.32, c.y + h * 0.36),
            pos2(c.x - w * 0.14, c.y),
        ];
        painter.add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
        painter.line_segment(
            [
                pos2(c.x - w * 0.34, c.y - h * 0.36),
                pos2(c.x - w * 0.34, c.y + h * 0.36),
            ],
            bar,
        );
    }
}

fn draw_skip(painter: &egui::Painter, rect: Rect, color: Color32, forward: bool, label: &str) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.45;
    let n = 24usize;
    let mut points = Vec::with_capacity(n + 1);
    for k in 0..=n {
        let t = k as f32 / n as f32;
        let angle = if forward {
            -2.15 + t * 5.0
        } else {
            2.15 - t * 5.0
        };
        points.push(c + Vec2::angled(angle) * r);
    }
    let stroke = Stroke::new(1.8, color);
    if points.len() >= 2 {
        let tip = *points.last().unwrap();
        let prev = points[points.len() - 2];
        let dir = (tip - prev).normalized();
        painter.add(egui::Shape::line(points, stroke));
        draw_arrowhead(painter, tip, dir, 4.0, color);
    }
    painter.text(
        c,
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(9.5),
        color,
    );
}

fn draw_shuffle(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let w = rect.width();
    let h = rect.height();
    let stroke = Stroke::new(1.8, color);
    let left = c.x - w * 0.42;
    let right = c.x + w * 0.42;
    let top = c.y - h * 0.30;
    let bottom = c.y + h * 0.30;
    painter.line_segment([pos2(left, bottom), pos2(right, top + h * 0.18)], stroke);
    painter.line_segment([pos2(left, top), pos2(right, bottom - h * 0.18)], stroke);
    painter.line_segment([pos2(right, top + h * 0.18), pos2(right, top)], stroke);
    painter.line_segment(
        [pos2(right, bottom - h * 0.18), pos2(right, bottom)],
        stroke,
    );
    draw_arrowhead(painter, pos2(right, top), vec2(1.0, -0.4), 3.6, color);
    draw_arrowhead(painter, pos2(right, bottom), vec2(1.0, 0.4), 3.6, color);
}

fn draw_repeat(painter: &egui::Painter, rect: Rect, color: Color32) {
    let l = rect.left() + rect.width() * 0.12;
    let r = rect.right() - rect.width() * 0.12;
    let t = rect.top() + rect.height() * 0.10;
    let b = rect.bottom() - rect.height() * 0.10;
    let stroke = Stroke::new(1.8, color);
    painter.add(egui::Shape::line(
        vec![pos2(r, t), pos2(l, t), pos2(l, b), pos2(r, b), pos2(r, t)],
        stroke,
    ));
    draw_arrowhead(painter, pos2(r, t), vec2(1.0, 0.0), 3.6, color);
    draw_arrowhead(painter, pos2(l, b), vec2(-1.0, 0.0), 3.6, color);
}

fn draw_speaker(
    painter: &egui::Painter,
    rect: Rect,
    color: Color32,
    muted: bool,
    has_volume: bool,
) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let stroke = Stroke::new(1.8, color);
    let points = vec![
        pos2(c.x - s * 0.42, c.y - s * 0.14),
        pos2(c.x - s * 0.25, c.y - s * 0.14),
        pos2(c.x - s * 0.03, c.y - s * 0.36),
        pos2(c.x - s * 0.03, c.y + s * 0.36),
        pos2(c.x - s * 0.25, c.y + s * 0.14),
        pos2(c.x - s * 0.42, c.y + s * 0.14),
    ];
    painter.add(egui::Shape::closed_line(points, stroke));
    if muted || !has_volume {
        painter.line_segment(
            [
                pos2(c.x + s * 0.12, c.y - s * 0.18),
                pos2(c.x + s * 0.38, c.y + s * 0.18),
            ],
            stroke,
        );
        painter.line_segment(
            [
                pos2(c.x + s * 0.38, c.y - s * 0.18),
                pos2(c.x + s * 0.12, c.y + s * 0.18),
            ],
            stroke,
        );
    } else {
        for radius in [s * 0.22, s * 0.38] {
            let center = pos2(c.x - s * 0.02, c.y);
            let mut arc = Vec::new();
            for k in 0..=8 {
                let angle = -0.85 + 1.7 * k as f32 / 8.0;
                arc.push(center + Vec2::angled(angle) * radius);
            }
            painter.add(egui::Shape::line(arc, Stroke::new(1.5, color)));
        }
    }
}

fn draw_fullscreen(painter: &egui::Painter, rect: Rect, color: Color32, fullscreen: bool) {
    let area = if fullscreen { rect.shrink(3.0) } else { rect };
    let l = area.left();
    let r = area.right();
    let t = area.top();
    let b = area.bottom();
    let c = area.width().min(area.height()) * 0.32;
    let stroke = Stroke::new(1.9, color);
    painter.line_segment([pos2(l, t + c), pos2(l, t)], stroke);
    painter.line_segment([pos2(l, t), pos2(l + c, t)], stroke);
    painter.line_segment([pos2(r, t + c), pos2(r, t)], stroke);
    painter.line_segment([pos2(r, t), pos2(r - c, t)], stroke);
    painter.line_segment([pos2(l, b - c), pos2(l, b)], stroke);
    painter.line_segment([pos2(l, b), pos2(l + c, b)], stroke);
    painter.line_segment([pos2(r, b - c), pos2(r, b)], stroke);
    painter.line_segment([pos2(r, b), pos2(r - c, b)], stroke);
}

fn draw_more(painter: &egui::Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    for dx in [-5.5f32, 0.0, 5.5] {
        painter.circle_filled(pos2(c.x + dx, c.y), 1.9, color);
    }
}

fn format_time(ms: u64) -> String {
    let total = ms / 1000;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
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

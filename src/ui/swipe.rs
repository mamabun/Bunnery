use egui::{Context, Event, Pos2, Rect, Response, TouchId, TouchPhase};

/// Gesture state for a horizontal swipe in a media viewer.
///
/// Touch screens do not always produce reliable pointer drags, so touch events
/// are read directly. Mouse drags still work through the widget response.
/// A second finger cancels the touch swipe so pinch zoom and other multi-touch
/// gestures keep working.
#[derive(Clone, Copy, Default)]
pub struct SwipeState {
    touch: TouchSwipe,
    active: bool,
    dx: f32,
}

/// Result of updating a swipe for the current frame.
#[derive(Clone, Copy, Default)]
pub struct SwipeUpdate {
    /// Horizontal distance the image should follow, in screen points.
    pub dx: f32,
    /// `1` for next, `-1` for previous, or `0` when the swipe did not step.
    pub step: i32,
}

impl SwipeState {
    /// Update the swipe from this frame's touch events and drag response.
    ///
    /// `area` is the gesture region in screen points. Touches that start inside
    /// a `blocked` rectangle (controls or panels) do not start a swipe.
    pub fn update(
        &mut self,
        ctx: &Context,
        area: Rect,
        blocked: &[Rect],
        enabled: bool,
        drag: &Response,
    ) -> SwipeUpdate {
        let threshold = (area.width() * 0.10).clamp(48.0, 110.0);
        let limit = area.width() * 0.65;
        let touch = self
            .touch
            .update(ctx, area, blocked, enabled, threshold, limit);
        let touch_owns = touch.saw_touch || touch.dragging || self.touch.is_active();
        let mut step = touch.step;
        if touch.dragging {
            self.active = true;
            self.dx = touch.dx;
        } else if touch.saw_touch {
            self.active = false;
            self.dx = 0.0;
        }
        if !enabled {
            self.active = false;
            self.dx = 0.0;
        } else if !touch_owns {
            let start_allowed = || {
                drag.interact_pointer_pos()
                    .is_some_and(|pos| !blocked.iter().any(|rect| rect.contains(pos)))
            };
            if drag.drag_started() && start_allowed() {
                self.active = true;
                self.dx = 0.0;
            }
            if self.active && drag.dragged() {
                self.dx = (self.dx + drag.drag_delta().x).clamp(-limit, limit);
            }
            if drag.drag_stopped() && self.active {
                step = swipe_step(self.dx, threshold);
                self.active = false;
                self.dx = 0.0;
            }
        }
        SwipeUpdate {
            dx: if self.active { self.dx } else { 0.0 },
            step,
        }
    }
}

fn swipe_step(dx: f32, threshold: f32) -> i32 {
    if dx <= -threshold {
        1
    } else if dx >= threshold {
        -1
    } else {
        0
    }
}

#[derive(Clone, Copy, Default)]
struct TouchSwipe {
    active: Option<ActiveTouch>,
    /// Number of fingers currently down anywhere on the window.
    down: u8,
}

#[derive(Clone, Copy)]
struct ActiveTouch {
    id: TouchId,
    start: Pos2,
    current: Pos2,
    cancelled: bool,
}

#[derive(Clone, Copy, Default)]
struct TouchUpdate {
    dx: f32,
    dragging: bool,
    step: i32,
    saw_touch: bool,
}

impl TouchSwipe {
    fn is_active(&self) -> bool {
        self.active.is_some()
    }

    fn update(
        &mut self,
        ctx: &Context,
        area: Rect,
        blocked: &[Rect],
        enabled: bool,
        threshold: f32,
        limit: f32,
    ) -> TouchUpdate {
        let mut update = TouchUpdate::default();
        ctx.input(|input| {
            for event in &input.events {
                let Event::Touch { id, phase, pos, .. } = event else {
                    continue;
                };
                update.saw_touch = true;
                match *phase {
                    TouchPhase::Start => {
                        self.down = self.down.saturating_add(1);
                        match self.active.as_mut() {
                            Some(active) if active.id != *id => active.cancelled = true,
                            Some(_) => {}
                            None if self.down == 1
                                && enabled
                                && area.contains(*pos)
                                && !blocked.iter().any(|rect| rect.contains(*pos)) =>
                            {
                                self.active = Some(ActiveTouch {
                                    id: *id,
                                    start: *pos,
                                    current: *pos,
                                    cancelled: false,
                                });
                            }
                            None => {}
                        }
                    }
                    TouchPhase::Move => {
                        if let Some(active) = self.active.as_mut()
                            && active.id == *id
                        {
                            active.current = *pos;
                        }
                    }
                    TouchPhase::End => {
                        if let Some(active) = self.active
                            && active.id == *id
                        {
                            let dx = pos.x - active.start.x;
                            let dy = pos.y - active.start.y;
                            if enabled && !active.cancelled && dx.abs() > dy.abs() * 1.2 {
                                update.step = swipe_step(dx, threshold);
                            }
                            self.active = None;
                        }
                        self.down = self.down.saturating_sub(1);
                    }
                    TouchPhase::Cancel => {
                        if self.active.is_some_and(|active| active.id == *id) {
                            self.active = None;
                        }
                        self.down = self.down.saturating_sub(1);
                    }
                }
            }
            if let Some(active) = self.active {
                if !enabled {
                    self.active = None;
                } else if !active.cancelled {
                    let dx = active.current.x - active.start.x;
                    let dy = active.current.y - active.start.y;
                    if dx.abs() >= dy.abs() * 0.5 {
                        update.dragging = true;
                        update.dx = dx.clamp(-limit, limit);
                    }
                }
            }
        });
        update
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{RawInput, TouchDeviceId, pos2, vec2};

    const DEVICE: TouchDeviceId = TouchDeviceId(1);

    fn touch(id: u64, phase: TouchPhase, x: f32, y: f32) -> Event {
        Event::Touch {
            device_id: DEVICE,
            id: TouchId(id),
            phase,
            pos: pos2(x, y),
            force: None,
        }
    }

    fn frame(ctx: &Context, swipe: &mut TouchSwipe, events: Vec<Event>) -> TouchUpdate {
        frame_blocked(ctx, swipe, events, &[])
    }

    fn frame_blocked(
        ctx: &Context,
        swipe: &mut TouchSwipe,
        events: Vec<Event>,
        blocked: &[Rect],
    ) -> TouchUpdate {
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let mut update = TouchUpdate::default();
        let input = RawInput {
            events,
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            update = swipe.update(ui.ctx(), area, blocked, true, 80.0, 500.0);
        });
        output.textures_delta.clear();
        update
    }

    #[test]
    fn horizontal_touch_swipes_step_and_follow() {
        let ctx = Context::default();
        let mut swipe = TouchSwipe::default();

        let start = frame(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::Start, 500.0, 300.0)],
        );
        assert!(start.dragging);
        assert_eq!(start.dx, 0.0);

        let moved = frame(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::Move, 380.0, 305.0)],
        );
        assert!(moved.dragging);
        assert_eq!(moved.dx, -120.0);
        assert_eq!(moved.step, 0);

        let end = frame(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::End, 370.0, 305.0)],
        );
        assert!(!swipe.is_active());
        assert_eq!(end.step, 1);

        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(2, TouchPhase::Start, 200.0, 300.0)],
        );
        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(2, TouchPhase::Move, 350.0, 300.0)],
        );
        let end = frame(
            &ctx,
            &mut swipe,
            vec![touch(2, TouchPhase::End, 360.0, 300.0)],
        );
        assert_eq!(end.step, -1);
    }

    #[test]
    fn touch_swipe_ignores_vertical_and_outside_starts() {
        let ctx = Context::default();
        let mut swipe = TouchSwipe::default();

        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::Start, 500.0, 100.0)],
        );
        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::Move, 520.0, 300.0)],
        );
        let end = frame(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::End, 520.0, 350.0)],
        );
        assert_eq!(end.step, 0);

        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(2, TouchPhase::Start, 900.0, 300.0)],
        );
        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(2, TouchPhase::Move, 200.0, 300.0)],
        );
        let end = frame(
            &ctx,
            &mut swipe,
            vec![touch(2, TouchPhase::End, 100.0, 300.0)],
        );
        assert_eq!(end.step, 0);
    }

    #[test]
    fn blocked_rect_ignores_swipe_start() {
        let ctx = Context::default();
        let mut swipe = TouchSwipe::default();
        let blocked = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 200.0));

        let _ = frame_blocked(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::Start, 500.0, 100.0)],
            &[blocked],
        );
        let _ = frame_blocked(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::Move, 200.0, 100.0)],
            &[blocked],
        );
        let end = frame_blocked(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::End, 150.0, 100.0)],
            &[blocked],
        );
        assert_eq!(end.step, 0);
    }

    #[test]
    fn second_touch_cancels_swipe() {
        let ctx = Context::default();
        let mut swipe = TouchSwipe::default();

        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::Start, 500.0, 300.0)],
        );
        let _ = frame(
            &ctx,
            &mut swipe,
            vec![
                touch(1, TouchPhase::Move, 420.0, 300.0),
                touch(2, TouchPhase::Start, 600.0, 300.0),
            ],
        );
        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::Move, 200.0, 300.0)],
        );
        let end = frame(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::End, 150.0, 300.0)],
        );
        assert_eq!(end.step, 0);
        assert!(!swipe.is_active());
        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(2, TouchPhase::End, 600.0, 300.0)],
        );
    }

    #[test]
    fn finger_outside_area_blocks_second_finger_swipe() {
        let ctx = Context::default();
        let mut swipe = TouchSwipe::default();

        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::Start, 900.0, 300.0)],
        );
        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(2, TouchPhase::Start, 500.0, 300.0)],
        );
        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(2, TouchPhase::Move, 200.0, 300.0)],
        );
        let end = frame(
            &ctx,
            &mut swipe,
            vec![touch(2, TouchPhase::End, 150.0, 300.0)],
        );
        assert_eq!(end.step, 0);
        assert!(!swipe.is_active());
        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(1, TouchPhase::End, 900.0, 300.0)],
        );

        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(3, TouchPhase::Start, 500.0, 300.0)],
        );
        let _ = frame(
            &ctx,
            &mut swipe,
            vec![touch(3, TouchPhase::End, 300.0, 300.0)],
        );
    }
}

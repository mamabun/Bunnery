/// Slide-in animation for a new media item after stepping in a viewer.
///
/// The animation stays pending until the new texture is ready, so a slow load
/// cannot use up the motion before the image or first video frame appears.
#[derive(Clone, Copy, Default)]
pub struct SlideState {
    dir: f32,
    started: f64,
}

impl SlideState {
    const SECONDS: f64 = 0.24;

    pub fn new(dir: f32) -> Self {
        Self { dir, started: 0.0 }
    }

    pub fn start(&mut self, dir: f32) {
        self.dir = dir;
        self.started = 0.0;
    }

    /// Return the horizontal offset and whether another frame is needed.
    pub fn update(&mut self, now: f64, width: f32, ready: bool) -> (f32, bool) {
        if self.dir == 0.0 || !ready {
            return (0.0, false);
        }
        if self.started <= 0.0 {
            self.started = now;
        }
        let progress = (((now - self.started) / Self::SECONDS) as f32).clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - progress).powi(3);
        let offset = self.dir * width * (1.0 - ease);
        if progress >= 1.0 {
            self.dir = 0.0;
            self.started = 0.0;
            (0.0, false)
        } else {
            (offset, true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SlideState;

    #[test]
    fn slide_waits_for_ready_and_finishes_at_zero() {
        let mut slide = SlideState::new(1.0);
        assert_eq!(slide.update(10.0, 400.0, false), (0.0, false));
        let (offset, active) = slide.update(10.0, 400.0, true);
        assert_eq!((offset, active), (400.0, true));
        let (offset, active) = slide.update(10.12, 400.0, true);
        assert!(offset > 0.0 && offset < 400.0);
        assert!(active);
        assert_eq!(slide.update(10.24, 400.0, true), (0.0, false));
        assert_eq!(slide.update(10.5, 400.0, true), (0.0, false));
    }

    #[test]
    fn slide_enters_from_the_requested_side() {
        let mut slide = SlideState::new(-1.0);
        assert_eq!(slide.update(2.0, 500.0, true), (-500.0, true));
        let (offset, active) = slide.update(2.12, 500.0, true);
        assert!(offset < 0.0 && offset > -500.0);
        assert!(active);
    }
}

//! Wheel classification, 1-pole discrete-wheel smoothing, autoscroll, and minimap geometry.

use chad::winit::event::MouseScrollDelta;
use sanscale::{Rect, Vec2};
use std::time::Duration;
use web_time::Instant;

/// Classifies discrete mouse-wheel notches vs precision touchpad / high-resolution wheel streams.
///
/// Precision streams (including Windows fractional `LineDelta` and web touchpad `PixelDelta`)
/// pass straight through so platform-delivered touchpad inertia never gets a second synthetic fling.
#[derive(Default)]
pub struct WheelDecoder {
    precision: Option<Instant>,
}

impl WheelDecoder {
    pub fn decode(
        &mut self,
        delta: &MouseScrollDelta,
        scale: f32,
        dpr: f32,
        now: Instant,
    ) -> (f32, f32, bool) {
        let in_burst = self
            .precision
            .is_some_and(|last| now.saturating_duration_since(last) < Duration::from_millis(200));
        let fractional = |v: f32| (v - v.round()).abs() > 0.001;
        let (dx, dy, precise) = match *delta {
            MouseScrollDelta::LineDelta(x, y) => {
                let is_precise =
                    fractional(x) || fractional(y) || (x != 0.0 && y != 0.0) || in_burst;
                (x * 48.0 * scale, y * 48.0 * scale, is_precise)
            }
            MouseScrollDelta::PixelDelta(p) => {
                let px = p.x as f32;
                let py = p.y as f32;
                let is_precise = if cfg!(target_arch = "wasm32") {
                    if in_burst || px.abs() > 0.01 {
                        true
                    } else {
                        let ly = (py / dpr.max(0.5)).abs();
                        let rounded = ly.round() as i32;
                        let looks_like_notch = ly >= 48.0
                            && (ly - ly.round()).abs() < 0.02
                            && (rounded % 10 == 0 || rounded % 12 == 0 || rounded == 53);
                        !looks_like_notch
                    }
                } else {
                    true
                };
                (px, py, is_precise)
            }
            _ => (0.0, 0.0, false),
        };
        if precise {
            self.precision = Some(now);
        }
        (dx, dy, precise)
    }
}

#[derive(Default)]
pub struct ScrollMotion {
    wheel: Option<f32>,
}

impl ScrollMotion {
    pub fn active(&self) -> bool {
        self.wheel.is_some()
    }

    pub fn stop(&mut self) {
        self.wheel = None;
    }

    pub fn shift(&mut self, delta: f32) {
        if let Some(target) = &mut self.wheel {
            *target = (*target + delta).max(0.0);
        }
    }

    /// Precision touchpad deltas pass straight through; discrete wheel notches ease into a
    /// 1-pole exponential target (`tau = 0.055s`) without inventing extra fling momentum.
    pub fn scroll(&mut self, value: f32, max: f32, amount: f32, precise: bool) -> f32 {
        if !amount.is_finite() || amount == 0.0 {
            return value;
        }
        if precise {
            self.wheel = None;
            return (value + amount).clamp(0.0, max);
        }
        let target = self.wheel.unwrap_or(value);
        let base = if (target - value) * amount < 0.0 {
            value
        } else {
            target
        };
        let next_target = (base + amount).clamp(0.0, max);
        self.wheel = (next_target != value).then_some(next_target);
        value
    }

    pub fn advance(&mut self, value: f32, max: f32, dt: f32, scale: f32) -> f32 {
        let Some(target) = self.wheel else {
            return value;
        };
        let target = target.clamp(0.0, max);
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        let mut next = value + (target - value) * (1.0 - (-dt / 0.055).exp());
        let settled = (target - next).abs() < 0.25 * scale;
        if settled {
            next = target;
        }
        self.wheel = (!settled).then_some(target);
        next
    }
}

/// Middle-button autoscroll state (click-toggle or hold-and-drag, matching Tau/Windows).
pub struct Autoscroll {
    pub anchor: Vec2,
    pub pointer: Vec2,
    pub pressed_at: Option<f64>,
}

impl Autoscroll {
    pub fn speed(&self, scale: f32) -> f32 {
        let distance = self.pointer.y - self.anchor.y;
        distance.signum() * ((distance.abs() - 6.0 * scale).max(0.0) * 30.0).min(7200.0 * scale)
    }
}

pub const MINIMAP_MOBILE_DP: f32 = 52.0;
pub const MINIMAP_DESKTOP_DP: f32 = 76.0;
pub const MINIMAP_JUMP_TAU_SECS: f32 = 0.035;

pub fn minimap_strip_width(viewport_width: f32, scale: f32) -> f32 {
    let dp = if viewport_width / scale < 760.0 {
        MINIMAP_MOBILE_DP
    } else {
        MINIMAP_DESKTOP_DP
    };
    (dp * scale).min(viewport_width * 0.20).max(32.0 * scale)
}

#[derive(Clone, Copy, Debug)]
pub struct MinimapGeometry {
    pub track: Rect,
    pub slider: Rect,
    pub scale_y: f32,
    pub map_scroll: f32,
    pub content_h: f32,
}

impl MinimapGeometry {
    pub fn compute(
        viewport: Rect,
        scroll_value: f32,
        scroll_max: f32,
        scale: f32,
    ) -> Option<Self> {
        if scroll_max <= 1.0 || viewport.height <= 0.0 || viewport.width <= 0.0 {
            return None;
        }
        let width = minimap_strip_width(viewport.width, scale);
        let col_w = (viewport.width - width).max(1.0);
        let scale_y = (width / col_w).clamp(0.06, 0.16);
        let track = Rect::new(
            viewport.x + viewport.width - width,
            viewport.y,
            width,
            viewport.height,
        );
        let content_h = (viewport.height + scroll_max) * scale_y;
        let slider_h = (viewport.height * scale_y).clamp(24.0 * scale, track.height);
        let ratio = (scroll_value / scroll_max).clamp(0.0, 1.0);
        let (slider_y, map_scroll) = if content_h <= track.height {
            (track.y + ratio * (content_h - slider_h).max(0.0), 0.0)
        } else {
            (
                track.y + ratio * (track.height - slider_h),
                ratio * (content_h - track.height),
            )
        };
        Some(Self {
            track,
            slider: Rect::new(track.x, slider_y, track.width, slider_h),
            scale_y,
            map_scroll,
            content_h,
        })
    }

    pub fn drag_travel(&self) -> f32 {
        (self.content_h.min(self.track.height) - self.slider.height).max(1.0)
    }

    pub fn scroll_for_drag(&self, point_y: f32, grab: f32, scroll_max: f32) -> f32 {
        ((point_y - self.track.y - grab * self.slider.height) / self.drag_travel()).clamp(0.0, 1.0)
            * scroll_max
    }

    pub fn scroll_for_jump(&self, point_y: f32, viewport_height: f32, scroll_max: f32) -> f32 {
        let doc_y = ((point_y - self.track.y + self.map_scroll) / self.scale_y).max(0.0);
        (doc_y - viewport_height * 0.5).clamp(0.0, scroll_max)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum MinimapDrag {
    Slider {
        grab: f32,
        start: Vec2,
        moved: bool,
        pending_jump: Option<f32>,
        touch: bool,
    },
    Track {
        start: Vec2,
        moved: bool,
        pending_jump: Option<f32>,
        touch: bool,
    },
}

#[derive(Default)]
pub struct MinimapState {
    pub drag: Option<MinimapDrag>,
    pub touch_finger: Option<usize>,
    pub jump_target: Option<f32>,
}

impl MinimapState {
    pub fn active(&self) -> bool {
        self.drag.is_some() || self.jump_target.is_some()
    }

    pub fn cancel(&mut self) {
        self.drag = None;
        self.touch_finger = None;
        self.jump_target = None;
    }

    pub fn press(
        &mut self,
        g: MinimapGeometry,
        point: Vec2,
        viewport_h: f32,
        scroll_max: f32,
        touch: Option<usize>,
    ) {
        let is_touch = touch.is_some();
        self.touch_finger = touch;
        let target = g.scroll_for_jump(point.y, viewport_h, scroll_max);
        let in_slider = point.x >= g.slider.x
            && point.x <= g.slider.x + g.slider.width
            && point.y >= g.slider.y
            && point.y <= g.slider.y + g.slider.height;
        if in_slider {
            if !is_touch {
                self.jump_target = None;
            }
            let grab = ((point.y - g.slider.y) / g.slider.height).clamp(0.0, 1.0);
            self.drag = Some(MinimapDrag::Slider {
                grab,
                start: point,
                moved: false,
                pending_jump: Some(target),
                touch: is_touch,
            });
        } else {
            let pending_jump = if is_touch {
                Some(target)
            } else {
                self.jump_target = Some(target);
                None
            };
            self.drag = Some(MinimapDrag::Track {
                start: point,
                moved: false,
                pending_jump,
                touch: is_touch,
            });
        }
    }

    /// Returns `Ok(Some(new_scroll_y))` if dragging scrubbed scroll,
    /// `Ok(None)` if still waiting for gesture threshold,
    /// `Err(())` if cancelled by a mobile right-edge horizontal back swipe.
    pub fn move_pointer(
        &mut self,
        g: MinimapGeometry,
        point: Vec2,
        scroll_max: f32,
        scale: f32,
    ) -> Result<Option<f32>, ()> {
        let Some(drag) = self.drag.as_mut() else {
            return Ok(None);
        };
        match drag {
            MinimapDrag::Slider {
                grab,
                start,
                moved,
                pending_jump,
                touch,
            } => {
                let threshold = if *touch { 8.0 * scale } else { 4.0 * scale };
                let dx = (point.x - start.x).abs();
                let dy = (point.y - start.y).abs();
                if !*moved && *touch && dx > 7.0 * scale && dx > dy {
                    self.drag = None;
                    self.touch_finger = None;
                    return Err(());
                }
                if *moved || (dy > threshold && (!*touch || dy >= dx)) {
                    *moved = true;
                    *pending_jump = None;
                    self.jump_target = None;
                    return Ok(Some(g.scroll_for_drag(point.y, *grab, scroll_max)));
                }
                Ok(None)
            }
            MinimapDrag::Track {
                start,
                moved,
                pending_jump,
                touch,
            } => {
                let threshold = if *touch { 8.0 * scale } else { 4.0 * scale };
                let dx = (point.x - start.x).abs();
                let dy = (point.y - start.y).abs();
                if !*moved && *touch && dx > 7.0 * scale && dx > dy {
                    self.drag = None;
                    self.touch_finger = None;
                    return Err(());
                }
                if *moved || (dy > threshold && (!*touch || dy >= dx)) {
                    *moved = true;
                    *pending_jump = None;
                    self.jump_target = None;
                    return Ok(Some(g.scroll_for_drag(point.y, 0.5, scroll_max)));
                }
                Ok(None)
            }
        }
    }

    /// Commits any deferred touch tap jump on release; returns `true` if a jump was started.
    pub fn release(&mut self) -> bool {
        self.touch_finger = None;
        match self.drag.take() {
            Some(
                MinimapDrag::Slider {
                    moved: false,
                    pending_jump: Some(target),
                    ..
                }
                | MinimapDrag::Track {
                    moved: false,
                    pending_jump: Some(target),
                    ..
                },
            ) => {
                self.jump_target = Some(target);
                true
            }
            _ => false,
        }
    }

    pub fn advance(&mut self, value: f32, max: f32, dt: f32, scale: f32) -> Option<f32> {
        let target = self.jump_target?.clamp(0.0, max);
        let diff = target - value;
        if diff.abs() <= 0.75 * scale {
            self.jump_target = None;
            Some(target)
        } else {
            let alpha = 1.0 - (-dt.clamp(0.001, 0.05) / MINIMAP_JUMP_TAU_SECS).exp();
            Some((value + diff * alpha).clamp(0.0, max))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_uses_one_pole_exponential_filter_and_settles() {
        let mut m = ScrollMotion::default();
        let mut y = 0.0;
        y = m.scroll(y, 1000.0, 120.0, false);
        assert_eq!(y, 0.0);
        assert!(m.active());

        // Advance at 60 fps and verify monotonic convergence to 120.0.
        let mut prev = y;
        for _ in 0..40 {
            y = m.advance(y, 1000.0, 1.0 / 60.0, 1.0);
            assert!(y >= prev && y <= 120.0);
            prev = y;
        }
        assert_eq!(y, 120.0);
        assert!(!m.active());
    }

    #[test]
    fn wheel_reversal_cancels_remaining_target_immediately() {
        let mut m = ScrollMotion::default();
        let mut y = 200.0;
        y = m.scroll(y, 1000.0, 120.0, false);
        y = m.advance(y, 1000.0, 0.016, 1.0);
        assert!(y > 200.0 && y < 320.0);
        let y_mid = y;
        // Reverse scroll starts from current visual y, not the unreached 320 target.
        y = m.scroll(y, 1000.0, -100.0, false);
        for _ in 1..=40 {
            y = m.advance(y, 1000.0, 0.016, 1.0);
        }
        assert!((y - (y_mid - 100.0)).abs() < 0.01);
    }

    #[test]
    fn wheel_decoder_keeps_windows_touchpad_burst_precision_without_second_fling() {
        let mut d = WheelDecoder::default();
        let t0 = Instant::now();
        let (_, dy0, p0) = d.decode(&MouseScrollDelta::LineDelta(0.0, -0.25), 1.0, 1.0, t0);
        assert!(p0);
        assert!((dy0 + 12.0).abs() < 0.01);
        // Subsequent whole-number LineDelta inside 200ms burst stays precision.
        let (_, _, p1) = d.decode(
            &MouseScrollDelta::LineDelta(0.0, -3.0),
            1.0,
            1.0,
            t0 + Duration::from_millis(16),
        );
        assert!(p1);
        // After 200ms idle, integer LineDelta returns to discrete wheel notch smoothing.
        let (_, _, p2) = d.decode(
            &MouseScrollDelta::LineDelta(0.0, -3.0),
            1.0,
            1.0,
            t0 + Duration::from_millis(300),
        );
        assert!(!p2);
    }

    #[test]
    fn minimap_geometry_slides_long_transcript_and_aligns_slider() {
        let vp = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let g0 = MinimapGeometry::compute(vp, 0.0, 20_000.0, 1.0).unwrap();
        assert_eq!(g0.slider.y, 0.0);
        assert_eq!(g0.map_scroll, 0.0);
        let g1 = MinimapGeometry::compute(vp, 20_000.0, 20_000.0, 1.0).unwrap();
        assert!(((g1.slider.y + g1.slider.height) - vp.height).abs() < 0.01);
        assert!(g1.map_scroll > 0.0);
        assert!((g1.scroll_for_drag(vp.height, 1.0, 20_000.0) - 20_000.0).abs() < 1.0);
    }

    #[test]
    fn autoscroll_deadzone_and_direction() {
        let mut a = Autoscroll {
            anchor: Vec2::new(100.0, 200.0),
            pointer: Vec2::new(100.0, 204.0),
            pressed_at: None,
        };
        assert_eq!(a.speed(1.0), 0.0);
        a.pointer.y = 250.0;
        assert!(a.speed(1.0) > 0.0);
        a.pointer.y = 150.0;
        assert!(a.speed(1.0) < 0.0);
    }

    #[test]
    fn minimap_touch_tap_jumps_and_horizontal_back_swipe_cancels() {
        let vp = Rect::new(0.0, 0.0, 390.0, 760.0);
        let g = MinimapGeometry::compute(vp, 4000.0, 4000.0, 1.0).unwrap();
        let edge = Vec2::new(g.track.x + g.track.width * 0.5, 120.0);
        let mut st = MinimapState::default();

        // Horizontal swipe left (mobile back gesture) cancels without jumping or scrubbing.
        st.press(g, edge, vp.height, 4000.0, Some(1));
        assert!(st.jump_target.is_none());
        assert_eq!(st.move_pointer(g, Vec2::new(edge.x - 16.0, edge.y + 2.0), 4000.0, 1.0), Err(()));
        assert!(!st.release());
        assert!(st.jump_target.is_none());

        // Clean tap (press -> release) commits smooth jump target.
        st.press(g, edge, vp.height, 4000.0, Some(2));
        assert!(st.jump_target.is_none());
        assert!(st.release());
        let target = st.jump_target.expect("tap must commit jump target");
        assert!(target < 3500.0);

        // Vertical touch drag scrubs directly and suppresses release jump.
        st.cancel();
        st.press(g, edge, vp.height, 4000.0, Some(3));
        let scrubbed = st.move_pointer(g, Vec2::new(edge.x, edge.y + 40.0), 4000.0, 1.0).unwrap();
        assert!(scrubbed.is_some());
        assert!(!st.release());
    }
}

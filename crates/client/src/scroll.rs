//! 1-pole exponential wheel smoothing and clamping touch fling physics (ported from Tau).
//! Uses millisecond timestamps from `chrono::Utc` so it works identically on native and wasm32.

use std::collections::VecDeque;

#[derive(Default)]
pub struct ScrollMotion {
    pub velocity: f32,
    wheel: Option<(f32, f64)>,
    fling: Option<Fling>,
    samples: VecDeque<(f64, f32)>,
    direction: f32,
}

impl ScrollMotion {
    pub fn active(&self) -> bool {
        self.wheel.is_some() || self.fling.is_some()
    }

    pub fn stop(&mut self) {
        *self = Self::default();
    }

    pub fn begin_drag(&mut self, position: f32, now_secs: f64) {
        self.stop();
        self.samples.push_back((now_secs, position));
    }

    pub fn sample(&mut self, position: f32, scale: f32, now_secs: f64) {
        if let Some(&(last, previous)) = self.samples.back() {
            if now_secs <= last {
                return;
            }
            let delta = position - previous;
            if (now_secs - last) > 0.040 || (delta.abs() > 3.0 * scale && self.direction * delta < 0.0) {
                self.samples.clear();
                self.samples.push_back((last, previous));
            }
            if delta.abs() > 3.0 * scale {
                self.direction = delta.signum();
            }
        }
        self.samples.push_back((now_secs, position));
        while self.samples.len() > 20
            || self
                .samples
                .front()
                .is_some_and(|(t, _)| now_secs - *t > 0.100)
        {
            self.samples.pop_front();
        }
    }

    pub fn end_drag(&mut self, now_secs: f64, scale: f32) {
        self.velocity = self
            .release_velocity(now_secs)
            .clamp(-8000.0 * scale, 8000.0 * scale);
        self.fling = Fling::new(self.velocity, scale);
        if self.fling.is_none() {
            self.velocity = 0.0;
        }
        self.samples.clear();
    }

    fn release_velocity(&self, now_secs: f64) -> f32 {
        let (Some(&(first, _)), Some(&(last, _))) = (self.samples.front(), self.samples.back())
        else {
            return 0.0;
        };
        if (now_secs - last) > 0.080 || (last - first) < 0.008 {
            return 0.0;
        }
        let (mut t, mut p, mut tt, mut tp) = (0.0, 0.0, 0.0, 0.0);
        for &(at, position) in &self.samples {
            let time = -(last - at);
            let position = position as f64;
            t += time;
            p += position;
            tt += time * time;
            tp += time * position;
        }
        let n = self.samples.len() as f64;
        let denom = tt - t * t / n;
        if denom.abs() < 1e-12 {
            return 0.0;
        }
        ((tp - t * p / n) / denom) as f32
    }

    /// Precision touchpad deltas pass straight through; discrete wheel notches target a
    /// 1-pole exponential filter (`tau = 0.065s`) without inventing extra fling momentum.
    pub fn scroll(&mut self, value: f32, max: f32, amount: f32, precise: bool, now_secs: f64) -> f32 {
        if !amount.is_finite() || amount == 0.0 {
            return value;
        }
        let target = self.wheel.map_or(value, |(t, _)| t);
        self.stop();
        if precise {
            return (value + amount).clamp(0.0, max);
        }
        let base = if (target - value) * amount < 0.0 {
            value
        } else {
            target
        };
        let target = (base + amount).clamp(0.0, max);
        if target != value {
            self.wheel = Some((target, now_secs));
        }
        value
    }

    pub fn advance(&mut self, value: f32, max: f32, dt: f32, scale: f32, now_secs: f64) -> f32 {
        let mut next = value;
        if let Some((target, last)) = self.wheel {
            let target = target.clamp(0.0, max);
            let elapsed = ((now_secs - last).max(0.0) as f32).min(0.1);
            next += (target - value) * (1.0 - (-elapsed / 0.065).exp());
            let settled = (target - next).abs() < 0.25 * scale;
            if settled {
                next = target;
            }
            self.wheel = (!settled).then_some((target, now_secs));
        }
        if let Some(fling) = &mut self.fling {
            let delta = fling.advance(if dt.is_finite() { dt.max(0.0) } else { 0.0 });
            next = (next + delta).clamp(0.0, max);
            self.velocity = fling.velocity();
            if fling.elapsed >= fling.duration
                || (next <= 0.0 && self.velocity < 0.0)
                || (next >= max && self.velocity > 0.0)
            {
                self.fling = None;
                self.velocity = 0.0;
            }
        }
        next
    }
}

struct Fling {
    initial_velocity: f32,
    duration: f32,
    elapsed: f32,
}

impl Fling {
    const RATE: f32 = 2.3582018;

    fn new(velocity: f32, scale: f32) -> Option<Self> {
        let logical_velocity = velocity / scale;
        if !logical_velocity.is_finite() || logical_velocity.abs() < 50.0 {
            return None;
        }
        let reference_velocity = 0.015 * (9.80665 * 39.37 * 160.0 * 0.84) / 0.35;
        let duration = Self::RATE
            * 0.35
            * (logical_velocity.abs() / reference_velocity).powf(1.0 / (Self::RATE - 1.0));
        Some(Self {
            initial_velocity: velocity,
            duration,
            elapsed: 0.0,
        })
    }

    fn remaining(&self) -> f32 {
        (1.0 - self.elapsed / self.duration).max(0.0)
    }

    fn velocity(&self) -> f32 {
        self.initial_velocity * self.remaining().powf(Self::RATE - 1.0)
    }

    fn advance(&mut self, dt: f32) -> f32 {
        let before = self.remaining().powf(Self::RATE);
        self.elapsed = (self.elapsed + dt).min(self.duration);
        self.initial_velocity * self.duration / Self::RATE
            * (before - self.remaining().powf(Self::RATE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_uses_one_pole_exponential_filter_and_settles() {
        let mut m = ScrollMotion::default();
        let mut y = 0.0;
        let mut t = 10.0;
        y = m.scroll(y, 1000.0, 120.0, false, t);
        assert_eq!(y, 0.0);
        assert!(m.active());

        // Advance at 60 fps and verify monotonic convergence to 120.0.
        let mut prev = y;
        for _ in 0..40 {
            t += 1.0 / 60.0;
            y = m.advance(y, 1000.0, 1.0 / 60.0, 1.0, t);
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
        y = m.scroll(y, 1000.0, 120.0, false, 1.0);
        y = m.advance(y, 1000.0, 0.016, 1.0, 1.016);
        assert!(y > 200.0 && y < 320.0);
        let y_mid = y;
        // Reverse scroll starts from current visual y, not the unreached 320 target.
        y = m.scroll(y, 1000.0, -100.0, false, 1.020);
        for i in 1..=40 {
            y = m.advance(y, 1000.0, 0.016, 1.0, 1.020 + i as f64 * 0.016);
        }
        assert!((y - (y_mid - 100.0)).abs() < 0.01);
    }
}

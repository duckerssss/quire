//! Tiny animation helpers: a value that moves toward a target over a fixed duration.
//! The app ticks animations from a ~60 Hz timer only while one is running.

/// Ease-out cubic for t in 0..1.
pub fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

#[derive(Clone, Copy, Debug)]
pub struct Anim {
    from: f32,
    to: f32,
    t0: u64,
    ms: f32,
}

impl Anim {
    pub fn at(v: f32) -> Anim {
        Anim { from: v, to: v, t0: 0, ms: 1.0 }
    }

    /// Start moving from the current value to `to` over `ms` milliseconds.
    pub fn go(&mut self, to: f32, ms: f32, now: u64) {
        if to == self.to {
            return;
        }
        self.from = self.get(now);
        self.to = to;
        self.t0 = now;
        self.ms = ms.max(1.0);
    }

    pub fn set(&mut self, v: f32) {
        *self = Anim::at(v);
    }

    pub fn get(&self, now: u64) -> f32 {
        let t = (now.saturating_sub(self.t0)) as f32 / 1e6 / self.ms;
        self.from + (self.to - self.from) * ease(t)
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn running(&self, now: u64) -> bool {
        self.get(now) != self.to && (now.saturating_sub(self.t0)) as f32 / 1e6 < self.ms
    }
}

/// Critically/high-damped spring integrator with `dt` clamping for frame-pause stability.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    pub stiffness: f32,
    pub damping: f32,
}

impl Spring {
    /// Creates a new spring resting at `initial` with the given `stiffness` and `damping`.
    pub fn new(initial: f32, stiffness: f32, damping: f32) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            stiffness: stiffness.max(0.0),
            damping: damping.max(0.0),
        }
    }

    /// Creates a snappy UI morph spring (`stiffness = 320.0`, `damping = 34.0`).
    pub fn ui_morph(initial: f32) -> Self {
        Self::new(initial, 320.0, 34.0)
    }

    /// Creates a bouncy micro-interaction spring (`stiffness = 420.0`, `damping = 26.0`).
    pub fn bouncy(initial: f32) -> Self {
        Self::new(initial, 420.0, 26.0)
    }

    /// Immediately snaps `value` and `target` to `val` with zero velocity.
    pub fn snap(&mut self, val: f32) {
        self.value = val;
        self.target = val;
        self.velocity = 0.0;
    }

    /// Updates the target position.
    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    /// Advances the spring by `dt` seconds (clamped to `<= 0.05` so pauses never explode).
    ///
    /// Uses semi-implicit Euler integration subdivided into small substeps when needed
    /// for unconditional stability at high stiffness.
    pub fn step(&mut self, dt: f32) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        let clamped_dt = dt.min(0.05);
        // Subdivide large steps (> 1/120s) to keep high-stiffness springs unconditionally stable.
        let substeps = ((clamped_dt / (1.0 / 120.0)).ceil() as usize).clamp(1, 8);
        let h = clamped_dt / substeps as f32;

        for _ in 0..substeps {
            let accel = -self.stiffness * (self.value - self.target) - self.damping * self.velocity;
            self.velocity += accel * h;
            self.value += self.velocity * h;
        }

        if self.is_settled(0.0005, 0.001) {
            self.value = self.target;
            self.velocity = 0.0;
        }
    }

    /// Returns `true` when position and velocity are within settling tolerances.
    pub fn is_settled(&self, eps_pos: f32, eps_vel: f32) -> bool {
        (self.value - self.target).abs() <= eps_pos && self.velocity.abs() <= eps_vel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converges_smoothly_without_blowup() {
        let mut s = Spring::ui_morph(44.0);
        s.set_target(196.0);
        for _ in 0..120 {
            s.step(1.0 / 60.0);
            assert!(s.value.is_finite());
            assert!(s.velocity.is_finite());
            assert!(s.value >= 44.0 && s.value <= 205.0);
        }
        assert!(s.is_settled(0.05, 0.05));
        assert!((s.value - 196.0).abs() < 0.05);
    }

    #[test]
    fn large_dt_is_clamped_and_stable() {
        let mut s = Spring::bouncy(0.0);
        s.set_target(100.0);
        for _ in 0..20 {
            // Simulate severe frame hitch (2.5 seconds)
            s.step(2.5);
            assert!(s.value.is_finite());
            assert!(s.value >= -5.0 && s.value <= 130.0);
        }
        assert!((s.value - 100.0).abs() < 0.5);
    }

    #[test]
    fn ignores_non_positive_or_nan_dt() {
        let mut s = Spring::ui_morph(10.0);
        s.set_target(50.0);
        s.step(0.0);
        s.step(-0.1);
        s.step(f32::NAN);
        assert_eq!(s.value, 10.0);
        assert_eq!(s.velocity, 0.0);
    }
}

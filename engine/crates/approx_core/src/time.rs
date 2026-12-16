use serde::{Deserialize, Serialize};

/// Monotonically increasing simulation tick counter.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct TickId(pub u64);

impl TickId {
    #[inline]
    pub const fn next(self) -> Self {
        Self(self.0 + 1)
    }

    #[inline]
    pub const fn advance(self, delta: u64) -> Self {
        Self(self.0 + delta)
    }
}

/// Fixed-timestep accumulator with optional `time_scale` for multiplayer clock dilation.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FixedTimestep {
    pub fixed_dt: f32,
    pub accumulator: f32,
    pub max_substeps: u32,
    /// Normally `1.0`. Clients may adjust by ±1-3% to stay aligned with server ticks.
    pub time_scale: f32,
}

impl Default for FixedTimestep {
    fn default() -> Self {
        Self::from_hz(60.0)
    }
}

impl FixedTimestep {
    pub fn from_hz(hz: f32) -> Self {
        Self {
            fixed_dt: 1.0 / hz,
            accumulator: 0.0,
            max_substeps: 8,
            time_scale: 1.0,
        }
    }

    /// Accumulates real frame delta and returns how many fixed ticks should run.
    pub fn accumulate(&mut self, real_dt: f32) -> u32 {
        let clamped_dt = real_dt.min(self.fixed_dt * self.max_substeps as f32);
        self.accumulator += clamped_dt * self.time_scale;
        let mut steps = 0;
        while self.accumulator >= self.fixed_dt && steps < self.max_substeps {
            self.accumulator -= self.fixed_dt;
            steps += 1;
        }
        steps
    }

    /// Interpolation factor `alpha` in `[0.0, 1.0]` for rendering between `prev` and `curr`.
    #[inline]
    pub fn alpha(&self) -> f32 {
        (self.accumulator / self.fixed_dt).clamp(0.0, 1.0)
    }
}

/// Deterministic, cross-platform SplitMix64 PRNG serialized inside `WorldSnapshot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeterministicRng {
    state: u64,
}

impl Default for DeterministicRng {
    fn default() -> Self {
        Self::new(0xA998_0C1E_D1CE_5EED)
    }
}

impl DeterministicRng {
    #[inline]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    #[inline]
    pub const fn state(&self) -> u64 {
        self.state
    }

    #[inline]
    pub fn set_state(&mut self, state: u64) {
        self.state = state;
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        (self.next_u64() >> 32) as u32
    }

    /// Uniform float in `[0.0, 1.0)`.
    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }

    /// Uniform float in `[min, max)`.
    #[inline]
    pub fn range_f32(&mut self, min: f32, max: f32) -> f32 {
        min + self.next_f32() * (max - min)
    }
}

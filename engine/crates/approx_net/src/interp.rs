//! High-ping smoothing engine:
//! - `NetClock`: EWMA RTT & jitter estimator + adaptive interpolation delay.
//! - `SnapshotInterpolator`: Cubic Hermite position + Quat Slerp interpolation + bounded extrapolation.
//! - `LocalPredictor`: Client-side prediction history & soft reconciliation for the local player.
//! - `ErrorSmoother`: Exponential visual offset decay preventing teleport pops.

use crate::protocol::{NetEntityState, NetId};
use approx_core::{PlayerInput, TickId};
use glam::{Quat, Vec3};
use std::collections::{BTreeMap, VecDeque};

/// Exponentially decaying visual error offsets applied in the renderer after corrections.
#[derive(Debug, Default, Clone)]
pub struct ErrorSmoother {
    offsets: BTreeMap<NetId, Vec3>,
    pub decay_rate: f32,
}

impl ErrorSmoother {
    pub fn new(decay_rate: f32) -> Self {
        Self {
            offsets: BTreeMap::new(),
            decay_rate,
        }
    }

    pub fn add_error(&mut self, net_id: NetId, delta: Vec3) {
        if delta.length_squared() < 1e-6 {
            return;
        }
        // Large teleports (> 5m) snap immediately instead of gliding through geometry.
        if delta.length() > 5.0 {
            self.offsets.remove(&net_id);
            return;
        }
        let entry = self.offsets.entry(net_id).or_insert(Vec3::ZERO);
        *entry += delta;
    }

    pub fn decay(&mut self, dt: f32) {
        let factor = (-self.decay_rate * dt).exp();
        self.offsets.retain(|_, v| {
            *v *= factor;
            v.length_squared() > 1e-5
        });
    }

    pub fn offset_for(&self, net_id: NetId) -> Vec3 {
        self.offsets.get(&net_id).copied().unwrap_or(Vec3::ZERO)
    }

    pub fn clear(&mut self) {
        self.offsets.clear();
    }
}

/// Smoothly tracks RTT, jitter, and computes an adaptive interpolation delay for high-ping links.
#[derive(Debug, Clone)]
pub struct NetClock {
    pub rtt_ms: f32,
    pub jitter_ms: f32,
    pub fixed_dt: f32,
    pub render_tick: f64,
    pub latest_server_tick: u64,
    initialized: bool,
}

impl NetClock {
    pub fn new(fixed_dt: f32) -> Self {
        Self {
            rtt_ms: 0.0,
            jitter_ms: 0.0,
            fixed_dt,
            render_tick: 0.0,
            latest_server_tick: 0,
            initialized: false,
        }
    }

    pub fn record_rtt(&mut self, sample_ms: f32) {
        if self.rtt_ms <= 0.1 {
            self.rtt_ms = sample_ms;
            self.jitter_ms = 5.0;
        } else {
            let diff = (sample_ms - self.rtt_ms).abs();
            self.jitter_ms = self.jitter_ms * 0.85 + diff * 0.15;
            self.rtt_ms = self.rtt_ms * 0.85 + sample_ms * 0.15;
        }
    }

    /// Adaptive buffer behind the latest server tick: crisp on LAN (~3 ticks / 50ms),
    /// widens smoothly up to ~12 ticks (~200ms) under heavy high-ping jitter so motion stays silky!
    pub fn interp_delay_ticks(&self) -> f64 {
        let tick_ms = (self.fixed_dt * 1000.0).max(1.0) as f64;
        let base = 3.0;
        let jitter_pad = (self.jitter_ms as f64 * 1.6) / tick_ms;
        (base + jitter_pad).clamp(3.0, 12.0)
    }

    pub fn interp_delay_ms(&self) -> u64 {
        (self.interp_delay_ticks() * self.fixed_dt as f64 * 1000.0).round() as u64
    }

    pub fn observe_server_tick(&mut self, tick: TickId) {
        if tick.0 > self.latest_server_tick {
            self.latest_server_tick = tick.0;
        }
        let target = (self.latest_server_tick as f64 - self.interp_delay_ticks()).max(0.0);
        if !self.initialized {
            self.render_tick = target;
            self.initialized = true;
        } else if (self.render_tick - target).abs() > 24.0 {
            // Hard snap only on huge lag spike / map reset
            self.render_tick = target;
        }
    }

    /// Advances `render_tick` smoothly by `dt`, gently steering toward `latest_server_tick - delay`.
    pub fn advance(&mut self, dt: f32) {
        if !self.initialized {
            return;
        }
        let target = (self.latest_server_tick as f64 - self.interp_delay_ticks()).max(0.0);
        let error = target - self.render_tick;
        // Proportional rate adjustment (±5%) keeps playback continuous with zero skips
        let rate = (1.0 + error * 0.04).clamp(0.95, 1.05);
        self.render_tick += (dt as f64 / self.fixed_dt as f64) * rate;
    }

    pub fn reset(&mut self, server_tick: TickId) {
        self.latest_server_tick = server_tick.0;
        self.render_tick = server_tick.0 as f64;
        self.initialized = true;
    }
}

/// Interpolated pose & velocity ready to apply to ECS + `PhysicsWorld`.
#[derive(Debug, Clone, Copy)]
pub struct SampledEntityState {
    pub net_id: NetId,
    pub position: Vec3,
    pub rotation: Quat,
    pub linear_velocity: Vec3,
    pub angular_velocity: Vec3,
}

/// Time-ordered buffer of server state updates performing Cubic Hermite interpolation
/// and bounded dead-reckoning extrapolation for smooth remote players & physics objects.
#[derive(Default)]
pub struct SnapshotInterpolator {
    /// Sorted by `TickId` (ascending). Keeps up to 48 recent snapshots (~1.5s at 30 Hz).
    frames: BTreeMap<TickId, BTreeMap<NetId, NetEntityState>>,
    latest_known: BTreeMap<NetId, (TickId, NetEntityState)>,
    max_frames: usize,
}

impl SnapshotInterpolator {
    pub fn new(max_frames: usize) -> Self {
        Self {
            frames: BTreeMap::new(),
            latest_known: BTreeMap::new(),
            max_frames: max_frames.max(8),
        }
    }

    pub fn clear(&mut self) {
        self.frames.clear();
        self.latest_known.clear();
    }

    pub fn remove_entity(&mut self, net_id: NetId) {
        self.latest_known.remove(&net_id);
        for map in self.frames.values_mut() {
            map.remove(&net_id);
        }
    }

    pub fn push_states(&mut self, server_tick: TickId, states: &[NetEntityState]) {
        let entry = self.frames.entry(server_tick).or_default();
        for &st in states {
            entry.insert(st.net_id, st);
            let update_latest = self
                .latest_known
                .get(&st.net_id)
                .map(|&(t, _)| server_tick >= t)
                .unwrap_or(true);
            if update_latest {
                self.latest_known.insert(st.net_id, (server_tick, st));
            }
        }
        while self.frames.len() > self.max_frames {
            if let Some(&oldest) = self.frames.keys().next() {
                self.frames.remove(&oldest);
            }
        }
    }

    /// Samples smooth interpolated (or briefly extrapolated) state for all tracked entities
    /// at continuous `render_tick`.
    pub fn sample(&self, render_tick: f64, fixed_dt: f32) -> Vec<SampledEntityState> {
        let mut out = Vec::with_capacity(self.latest_known.len());

        for (&net_id, &(latest_t, latest_st)) in &self.latest_known {
            // Find closest bracketing snapshots containing `net_id`: prev <= render_tick <= next
            let mut prev: Option<(TickId, NetEntityState)> = None;
            let mut next: Option<(TickId, NetEntityState)> = None;

            for (&t, map) in &self.frames {
                if let Some(&st) = map.get(&net_id) {
                    if (t.0 as f64) <= render_tick {
                        prev = Some((t, st));
                    } else if next.is_none() {
                        next = Some((t, st));
                        break;
                    }
                }
            }

            let sampled = match (prev, next) {
                (Some((t0, s0)), Some((t1, s1))) if t1.0 > t0.0 => {
                    let span_ticks = (t1.0 - t0.0) as f64;
                    let u = ((render_tick - t0.0 as f64) / span_ticks).clamp(0.0, 1.0) as f32;
                    let span_sec = span_ticks as f32 * fixed_dt;

                    let p0 = s0.position();
                    let p1 = s1.position();
                    let v0 = s0.linear_velocity();
                    let v1 = s1.linear_velocity();

                    // Cubic Hermite spline for smooth curved motion (clamped against teleports)
                    let pos = if (p1 - p0).length_squared() < 25.0 {
                        hermite_vec3(p0, v0 * span_sec, p1, v1 * span_sec, u)
                    } else {
                        p1
                    };
                    let rot = s0.rotation().slerp(s1.rotation(), u);
                    let linvel = v0.lerp(v1, u);
                    let angvel = s0.angular_velocity().lerp(s1.angular_velocity(), u);

                    SampledEntityState {
                        net_id,
                        position: pos,
                        rotation: rot,
                        linear_velocity: linvel,
                        angular_velocity: angvel,
                    }
                }
                (Some((t0, s0)), None) => {
                    // Brief packet delay -> bounded dead-reckoning extrapolation (max 180ms)
                    let extrap_sec = ((render_tick - t0.0 as f64).max(0.0) as f32 * fixed_dt)
                        .min(0.18);
                    let damp = (-extrap_sec * 3.0).exp();
                    let pos = s0.position() + s0.linear_velocity() * extrap_sec * damp;
                    SampledEntityState {
                        net_id,
                        position: pos,
                        rotation: s0.rotation(),
                        linear_velocity: s0.linear_velocity() * damp,
                        angular_velocity: s0.angular_velocity() * damp,
                    }
                }
                (None, Some((_, s1))) | (Some((_, s1)), Some(_)) => SampledEntityState {
                    net_id,
                    position: s1.position(),
                    rotation: s1.rotation(),
                    linear_velocity: s1.linear_velocity(),
                    angular_velocity: s1.angular_velocity(),
                },
                (None, None) => {
                    let _ = latest_t;
                    SampledEntityState {
                        net_id,
                        position: latest_st.position(),
                        rotation: latest_st.rotation(),
                        linear_velocity: latest_st.linear_velocity(),
                        angular_velocity: latest_st.angular_velocity(),
                    }
                }
            };

            out.push(sampled);
        }

        out
    }
}

#[inline]
fn hermite_vec3(p0: Vec3, m0: Vec3, p1: Vec3, m1: Vec3, t: f32) -> Vec3 {
    let t2 = t * t;
    let t3 = t2 * t;
    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
    let h10 = t3 - 2.0 * t2 + t;
    let h01 = -2.0 * t3 + 3.0 * t2;
    let h11 = t3 - t2;
    p0 * h00 + m0 * h10 + p1 * h01 + m1 * h11
}

/// Recorded local prediction frame for client-side reconciliation.
#[derive(Debug, Clone, Copy)]
pub struct PredictedFrame {
    pub tick: TickId,
    pub input: PlayerInput,
    pub position: Vec3,
    pub velocity: Vec3,
}

/// Reconciliation result for the local predicted player.
#[derive(Debug, Clone)]
pub enum ReconcileResult {
    /// Prediction matched server within tolerance (no correction needed).
    InSync,
    /// Small/medium divergence: replay pending inputs from authoritative server state + smooth error.
    SoftReconcile {
        authoritative: NetEntityState,
        pending_inputs: Vec<(TickId, PlayerInput)>,
    },
    /// Huge teleport (> 5m): snap directly to server state.
    HardSnap(NetEntityState),
}

/// Maintains the local player's predicted tick history for zero-latency movement + reconciliation.
#[derive(Default)]
pub struct LocalPredictor {
    history: VecDeque<PredictedFrame>,
    max_history: usize,
    pub tolerance_m: f32,
}

impl LocalPredictor {
    pub fn new(max_history: usize, tolerance_m: f32) -> Self {
        Self {
            history: VecDeque::with_capacity(max_history),
            max_history,
            tolerance_m,
        }
    }

    pub fn clear(&mut self) {
        self.history.clear();
    }

    pub fn record(&mut self, tick: TickId, input: PlayerInput, position: Vec3, velocity: Vec3) {
        self.history.push_back(PredictedFrame {
            tick,
            input,
            position,
            velocity,
        });
        while self.history.len() > self.max_history {
            self.history.pop_front();
        }
    }

    /// Evaluates an authoritative server state at `server_tick` against our predicted history.
    pub fn evaluate(&mut self, server_tick: TickId, auth: NetEntityState) -> ReconcileResult {
        // Drop acknowledged frames older than `server_tick`
        while let Some(front) = self.history.front() {
            if front.tick < server_tick {
                self.history.pop_front();
            } else {
                break;
            }
        }

        let auth_pos = auth.position();
        let Some(matched) = self.history.iter().find(|f| f.tick == server_tick) else {
            return ReconcileResult::HardSnap(auth);
        };

        let err = (matched.position - auth_pos).length();
        if err <= self.tolerance_m {
            return ReconcileResult::InSync;
        }
        if err > 5.0 {
            self.history.clear();
            return ReconcileResult::HardSnap(auth);
        }

        let pending_inputs: Vec<(TickId, PlayerInput)> = self
            .history
            .iter()
            .filter(|f| f.tick > server_tick)
            .map(|f| (f.tick, f.input))
            .collect();

        ReconcileResult::SoftReconcile {
            authoritative: auth,
            pending_inputs,
        }
    }
}

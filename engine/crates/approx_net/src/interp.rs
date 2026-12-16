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
    estimated_server_tick: f64,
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
            estimated_server_tick: 0.0,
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

    /// Adaptive buffer behind the latest server tick: crisp on LAN (~3.5 ticks / 58ms so 30 Hz
    /// snapshots always have a bracketing future frame), widening smoothly up to ~12 ticks (~200ms)
    /// under heavy high-ping jitter so motion stays silky!
    pub fn interp_delay_ticks(&self) -> f64 {
        let tick_ms = (self.fixed_dt * 1000.0).max(1.0) as f64;
        let base = 3.5;
        let jitter_pad = (self.jitter_ms as f64 * 1.6) / tick_ms;
        (base + jitter_pad).clamp(3.5, 12.0)
    }

    pub fn interp_delay_ms(&self) -> u64 {
        (self.interp_delay_ticks() * self.fixed_dt as f64 * 1000.0).round() as u64
    }

    pub fn observe_server_tick(&mut self, tick: TickId) {
        if tick.0 > self.latest_server_tick {
            self.latest_server_tick = tick.0;
        }
        let observed = self.latest_server_tick as f64;
        if !self.initialized {
            self.estimated_server_tick = observed;
            self.render_tick = (observed - self.interp_delay_ticks()).max(0.0);
            self.initialized = true;
        } else {
            let err = observed - self.estimated_server_tick;
            if err.abs() > 8.0 {
                self.estimated_server_tick = observed;
            } else {
                // Gently track server clock without sawtooth jumps between 30 Hz snapshot ticks
                self.estimated_server_tick += err * 0.25;
            }
            let target = (self.estimated_server_tick - self.interp_delay_ticks()).max(0.0);
            if (self.render_tick - target).abs() > 24.0 {
                // Hard snap only on huge lag spike / map reset
                self.render_tick = target;
            }
        }
    }

    /// Advances `render_tick` smoothly by `dt`, gently steering toward `estimated_server_tick - delay`.
    pub fn advance(&mut self, dt: f32) {
        if !self.initialized {
            return;
        }
        let step_ticks = dt as f64 / self.fixed_dt as f64;
        self.estimated_server_tick += step_ticks;
        let target = (self.estimated_server_tick - self.interp_delay_ticks()).max(0.0);
        let error = target - self.render_tick;
        // Proportional rate adjustment (±5%) keeps playback continuous with zero skips
        let rate = (1.0 + error * 0.04).clamp(0.95, 1.05);
        self.render_tick += step_ticks * rate;
    }

    pub fn reset(&mut self, server_tick: TickId) {
        self.latest_server_tick = server_tick.0;
        self.estimated_server_tick = server_tick.0 as f64;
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
        let floor_tick = if render_tick >= 0.0 {
            Some(TickId(render_tick.floor() as u64))
        } else {
            None
        };

        for (&net_id, &(latest_t, latest_st)) in &self.latest_known {
            // Find closest bracketing snapshots containing `net_id`: prev <= render_tick < next
            let prev = floor_tick.and_then(|ft| {
                self.frames
                    .range(..=ft)
                    .rev()
                    .find_map(|(&t, map)| map.get(&net_id).map(|&st| (t, st)))
            });
            let next_start = floor_tick
                .map(|ft| TickId(ft.0.saturating_add(1)))
                .unwrap_or(TickId(0));
            let next = self
                .frames
                .range(next_start..)
                .find_map(|(&t, map)| map.get(&net_id).map(|&st| (t, st)));

            let sampled = match (prev, next) {
                (Some((t0, s0)), Some((t1, s1))) if t1.0 > t0.0 => {
                    let span_ticks = (t1.0 - t0.0) as f64;
                    let u = ((render_tick - t0.0 as f64) / span_ticks).clamp(0.0, 1.0) as f32;
                    let span_sec = span_ticks as f32 * fixed_dt;

                    let p0 = s0.position();
                    let p1 = s1.position();
                    let v0 = s0.linear_velocity();
                    let v1 = s1.linear_velocity();

                    // Cubic Hermite spline for smooth curved motion (snap cleanly on >5m teleports)
                    let pos = if (p1 - p0).length_squared() < 25.0 {
                        hermite_vec3(p0, v0 * span_sec, p1, v1 * span_sec, u)
                    } else if u < 0.5 {
                        p0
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
    /// Small/medium divergence: includes both pending inputs and exact `(delta_pos, delta_vel)`
    /// at `authoritative` tick so physics-driven clients can apply soft offset corrections
    /// without discarding Rapier collisions against props, ramps, and platforms.
    SoftReconcile {
        authoritative: NetEntityState,
        delta_pos: Vec3,
        delta_vel: Vec3,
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
    first_recorded_tick: Option<TickId>,
}

impl LocalPredictor {
    pub fn new(max_history: usize, tolerance_m: f32) -> Self {
        Self {
            history: VecDeque::with_capacity(max_history),
            max_history,
            tolerance_m,
            first_recorded_tick: None,
        }
    }

    pub fn clear(&mut self) {
        self.history.clear();
        self.first_recorded_tick = None;
    }

    pub fn record(&mut self, tick: TickId, input: PlayerInput, position: Vec3, velocity: Vec3) {
        if self.first_recorded_tick.is_none() {
            self.first_recorded_tick = Some(tick);
        }
        self.history.push_back(PredictedFrame {
            tick,
            input,
            position,
            velocity,
        });
        while self.history.len() > self.max_history {
            if let Some(evicted) = self.history.pop_front() {
                self.first_recorded_tick = Some(evicted.tick.next());
            }
        }
    }

    /// Shifts remaining unacknowledged predicted frames by `delta_pos` after a soft correction
    /// so subsequent `StateUpdate`s don't re-apply the same correction.
    pub fn shift_history(&mut self, delta_pos: Vec3) {
        for frame in &mut self.history {
            frame.position += delta_pos;
        }
    }

    /// Evaluates an authoritative server state at `server_tick` against our predicted history.
    pub fn evaluate(&mut self, server_tick: TickId, auth: NetEntityState) -> ReconcileResult {
        // Ignore authoritative ticks from before client prediction started (prevents false
        // backward HardSnaps right after Welcome/MapSnapshot).
        if self
            .first_recorded_tick
            .is_some_and(|first| server_tick < first)
        {
            return ReconcileResult::InSync;
        }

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

        let delta_pos = auth_pos - matched.position;
        let delta_vel = auth.linear_velocity() - matched.velocity;
        let err = delta_pos.length();
        if err <= self.tolerance_m {
            return ReconcileResult::InSync;
        }
        if err > 5.0 {
            self.history.clear();
            self.first_recorded_tick = None;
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
            delta_pos,
            delta_vel,
            pending_inputs,
        }
    }
}

/// Soft correction produced by [`PropPredictor`] for a client-predicted dynamic physics prop.
#[derive(Debug, Clone, Copy)]
pub struct PropCorrection {
    pub position: Vec3,
    pub rotation: Quat,
    pub linear_velocity: Vec3,
    pub angular_velocity: Vec3,
    /// Visual offset (`old_pos - new_pos`) to feed into `ErrorSmoother` for zero pop.
    pub visual_error_delta: Vec3,
}

#[derive(Debug, Clone, Copy)]
struct PropFrame {
    tick: TickId,
    position: Vec3,
    rotation: Quat,
    linear_velocity: Vec3,
}

#[derive(Default)]
struct PropTrack {
    history: VecDeque<PropFrame>,
    first_recorded_tick: Option<TickId>,
}

/// Client-side predictor & soft reconciler for dynamic physics props (`crates`, `balls`, etc.).
///
/// Allows the local player to push dynamic props with **0 ms latency** in local Rapier physics
/// while gently converging toward authoritative server states without pulling props backward by RTT.
pub struct PropPredictor {
    tracks: BTreeMap<NetId, PropTrack>,
    max_history: usize,
    pub tolerance_m: f32,
}

impl Default for PropPredictor {
    fn default() -> Self {
        Self::new(96, 0.08)
    }
}

impl PropPredictor {
    pub fn new(max_history: usize, tolerance_m: f32) -> Self {
        Self {
            tracks: BTreeMap::new(),
            max_history: max_history.max(16),
            tolerance_m,
        }
    }

    pub fn clear(&mut self) {
        self.tracks.clear();
    }

    pub fn remove_entity(&mut self, net_id: NetId) {
        self.tracks.remove(&net_id);
    }

    /// Records the post-physics pose & velocity of a moving dynamic prop for `tick`.
    pub fn record(&mut self, tick: TickId, net_id: NetId, pos: Vec3, rot: Quat, vel: Vec3) {
        let track = self.tracks.entry(net_id).or_default();
        if track.first_recorded_tick.is_none() {
            track.first_recorded_tick = Some(tick);
        }
        if track.history.back().is_some_and(|b| b.tick == tick) {
            if let Some(back) = track.history.back_mut() {
                back.position = pos;
                back.rotation = rot;
                back.linear_velocity = vel;
            }
            return;
        }
        track.history.push_back(PropFrame {
            tick,
            position: pos,
            rotation: rot,
            linear_velocity: vel,
        });
        while track.history.len() > self.max_history {
            if let Some(evicted) = track.history.pop_front() {
                track.first_recorded_tick = Some(evicted.tick.next());
            }
        }
    }

    /// Compares authoritative server state at `server_tick` against our predicted history at
    /// `server_tick` (if available) or current state (if the prop was sleeping locally while a
    /// remote player pushed it), returning a smooth correction when needed.
    pub fn evaluate(
        &mut self,
        server_tick: TickId,
        auth: NetEntityState,
        lead_ticks: f32,
        fixed_dt: f32,
        current_pos: Vec3,
        current_rot: Quat,
        current_vel: Vec3,
    ) -> Option<PropCorrection> {
        let auth_pos = auth.position();
        let auth_rot = auth.rotation();
        let auth_vel = auth.linear_velocity();
        let auth_ang = auth.angular_velocity();

        let track = self.tracks.entry(auth.net_id).or_default();
        if track
            .first_recorded_tick
            .is_some_and(|first| server_tick < first)
        {
            return None;
        }

        while let Some(front) = track.history.front() {
            if front.tick < server_tick {
                track.history.pop_front();
            } else {
                break;
            }
        }

        if let Some(matched) = track.history.iter().find(|f| f.tick == server_tick) {
            let delta = auth_pos - matched.position;
            let vel_err = (auth_vel - matched.linear_velocity).length();
            let rot_dot = auth_rot.dot(matched.rotation).abs();
            let err = delta.length();

            if err <= self.tolerance_m && vel_err <= 0.45 && rot_dot > 0.995 {
                return None;
            }

            if err > 3.0 {
                track.history.clear();
                track.first_recorded_tick = None;
                let target_pos = auth_pos + auth_vel * (lead_ticks * fixed_dt).min(0.18);
                return Some(PropCorrection {
                    position: target_pos,
                    rotation: auth_rot,
                    linear_velocity: auth_vel,
                    angular_velocity: auth_ang,
                    visual_error_delta: current_pos - target_pos,
                });
            }

            let pos_blend = 0.45;
            let vel_blend = 0.45;
            let applied_delta = delta * pos_blend;
            let new_pos = current_pos + applied_delta;
            let new_rot = current_rot.slerp(auth_rot, 0.35);
            let new_vel = current_vel.lerp(auth_vel, vel_blend);

            for frame in &mut track.history {
                frame.position += applied_delta;
            }

            return Some(PropCorrection {
                position: new_pos,
                rotation: new_rot,
                linear_velocity: new_vel,
                angular_velocity: auth_ang,
                visual_error_delta: -applied_delta,
            });
        }

        // Prop had no predicted history at `server_tick` (e.g. asleep locally when pushed by a
        // remote player, or newly active). Gently pull toward extrapolated server pose!
        let extrap_sec = (lead_ticks * fixed_dt).clamp(0.0, 0.16);
        let target_pos = auth_pos + auth_vel * extrap_sec;
        let delta = target_pos - current_pos;
        let err = delta.length();
        let vel_err = (auth_vel - current_vel).length();
        let rot_dot = auth_rot.dot(current_rot).abs();

        if err <= self.tolerance_m && vel_err <= 0.35 && rot_dot > 0.995 {
            return None;
        }

        let (new_pos, new_rot, new_vel) = if err > 3.0 {
            (target_pos, auth_rot, auth_vel)
        } else {
            let blend = 0.45;
            (
                current_pos + delta * blend,
                current_rot.slerp(auth_rot, 0.4),
                current_vel.lerp(auth_vel, 0.55),
            )
        };

        Some(PropCorrection {
            position: new_pos,
            rotation: new_rot,
            linear_velocity: new_vel,
            angular_velocity: auth_ang,
            visual_error_delta: current_pos - new_pos,
        })
    }
}

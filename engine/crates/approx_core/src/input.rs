use crate::time::TickId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Unique player identifier for tick-addressed inputs and multiplayer ownership.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct PlayerId(pub u32);

pub const BTN_JUMP: u32 = 1 << 0;
pub const BTN_FIRE: u32 = 1 << 1;
pub const BTN_SPRINT: u32 = 1 << 2;
pub const BTN_CROUCH: u32 = 1 << 3;
pub const BTN_INTERACT: u32 = 1 << 4;

/// Compact deterministic input frame bound to a specific `(TickId, PlayerId)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PlayerInput {
    /// Forward/back and strafe axis in `[-1.0, 1.0]`.
    pub move_axis: [f32; 2],
    /// View yaw (radians) and pitch (radians).
    pub yaw: f32,
    pub pitch: f32,
    /// Bitmask of action buttons (`BTN_*`).
    pub buttons: u32,
}

impl PlayerInput {
    #[inline]
    pub fn is_pressed(&self, flag: u32) -> bool {
        (self.buttons & flag) != 0
    }

    #[inline]
    pub fn set_button(&mut self, flag: u32, pressed: bool) {
        if pressed {
            self.buttons |= flag;
        } else {
            self.buttons &= !flag;
        }
    }

    /// Quantizes float axes to prevent NaN/Inf or out-of-range inputs from untrusted clients.
    pub fn sanitize(mut self) -> Self {
        for v in &mut self.move_axis {
            *v = if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
        }
        if !self.yaw.is_finite() {
            self.yaw = 0.0;
        }
        self.pitch = if self.pitch.is_finite() {
            self.pitch.clamp(-1.55, 1.55)
        } else {
            0.0
        };
        self
    }
}

/// Deterministic log of inputs indexed by `(TickId, PlayerId)`.
///
/// Uses `BTreeMap` to guarantee identical iteration order on all platforms.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InputLog {
    entries: BTreeMap<(TickId, PlayerId), PlayerInput>,
    latest_per_player: BTreeMap<PlayerId, PlayerInput>,
    #[serde(default)]
    latest_tick_per_player: BTreeMap<PlayerId, TickId>,
    max_history_ticks: u64,
}

impl InputLog {
    pub fn new(max_history_ticks: u64) -> Self {
        Self {
            entries: BTreeMap::new(),
            latest_per_player: BTreeMap::new(),
            latest_tick_per_player: BTreeMap::new(),
            max_history_ticks,
        }
    }

    pub fn record(&mut self, tick: TickId, player: PlayerId, input: PlayerInput) {
        let sanitized = input.sanitize();
        self.entries.insert((tick, player), sanitized);
        let should_update_latest = self
            .latest_tick_per_player
            .get(&player)
            .map(|&prev_tick| tick >= prev_tick)
            .unwrap_or(true);
        if should_update_latest {
            self.latest_tick_per_player.insert(player, tick);
            self.latest_per_player.insert(player, sanitized);
        }
        if self.max_history_ticks > 0 && tick.0 > self.max_history_ticks {
            let cutoff = TickId(tick.0 - self.max_history_ticks);
            self.prune_before(cutoff);
        }
    }

    pub fn get(&self, tick: TickId, player: PlayerId) -> Option<PlayerInput> {
        self.entries.get(&(tick, player)).copied()
    }

    /// Returns exact input for `(tick, player)`, or falls back to the player's latest known input
    /// recorded at or before `tick` (never leaks future buffered inputs backward in time).
    pub fn get_or_latest(&self, tick: TickId, player: PlayerId) -> PlayerInput {
        if let Some(&exact) = self.entries.get(&(tick, player)) {
            return exact;
        }
        if self
            .latest_tick_per_player
            .get(&player)
            .is_some_and(|&lt| lt <= tick)
        {
            return self
                .latest_per_player
                .get(&player)
                .copied()
                .unwrap_or_default();
        }
        self.entries
            .range(..=(tick, player))
            .rev()
            .find(|(&(_, p), _)| p == player)
            .map(|(_, &inp)| inp)
            .unwrap_or_default()
    }

    /// Iterates over all recorded `(PlayerId, PlayerInput)` for a specific tick in deterministic order.
    pub fn inputs_for_tick(&self, tick: TickId) -> Vec<(PlayerId, PlayerInput)> {
        self.entries
            .range((tick, PlayerId(0))..=(tick, PlayerId(u32::MAX)))
            .map(|(&(_, p), &inp)| (p, inp))
            .collect()
    }

    /// Collects the player's recent `(TickId, PlayerInput)` history for redundant UDP packets.
    pub fn recent_for_player(
        &self,
        player: PlayerId,
        up_to: TickId,
        count: u64,
    ) -> Vec<(TickId, PlayerInput)> {
        let start = TickId(up_to.0.saturating_sub(count.saturating_sub(1)));
        let mut out = Vec::with_capacity(count as usize);
        for t in start.0..=up_to.0 {
            let tick = TickId(t);
            if let Some(inp) = self.entries.get(&(tick, player)) {
                out.push((tick, *inp));
            }
        }
        out
    }

    pub fn prune_before(&mut self, cutoff: TickId) {
        self.entries.retain(|&(t, _), _| t >= cutoff);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.latest_per_player.clear();
        self.latest_tick_per_player.clear();
    }
}

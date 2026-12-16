use crate::interp::{
    ErrorSmoother, LocalPredictor, NetClock, PropPredictor, ReconcileResult, SampledEntityState,
    SnapshotInterpolator,
};
use crate::protocol::{Channel, NetEntityState, NetId, NetMessage, NetSpawnDesc, PeerId};
use crate::transport::NetTransport;
use approx_core::{ApproxWorld, PlayerId, PlayerInput, TickId, TYPE_NET_ID};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_SESSION_NONCE: AtomicU64 = AtomicU64::new(1);

fn alloc_session_nonce() -> u64 {
    let seq = NEXT_SESSION_NONCE.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    (nanos ^ (seq.wrapping_mul(0x9E37_79B9_7F4A_7C15))).max(1)
}

/// Server replication configuration.
#[derive(Debug, Clone, Copy)]
pub struct ServerConfig {
    /// Broadcast `StateUpdate` every `N` simulation ticks (default `2` = 30 Hz at 60 Hz sim).
    pub snapshot_every_n_ticks: u64,
    /// Max entities packed per single UDP `StateUpdate` datagram (keeps every packet < 1100 bytes).
    pub max_entities_per_packet: usize,
    /// Peer inactivity timeout in milliseconds before disconnecting.
    pub peer_timeout_ms: u64,
    /// Optional spatial interest culling radius (meters) used by `broadcast_state_update_with_interest`.
    pub interest_radius: Option<f32>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            snapshot_every_n_ticks: 2,
            max_entities_per_packet: 22,
            peer_timeout_ms: 8000,
            interest_radius: None,
        }
    }
}

struct ClientRecord {
    peer_id: PeerId,
    session_nonce: u64,
    last_received_input_tick: TickId,
    last_heard_ms: u64,
}

/// Authoritative multiplayer server replicating entity spawns, despawns, map resets, and
/// compact pose/velocity updates in MTU-safe datagrams.
pub struct NetServer<T: NetTransport> {
    pub transport: T,
    pub config: ServerConfig,
    pub map_name: String,
    clients: BTreeMap<PeerId, ClientRecord>,
    newly_joined: Vec<PeerId>,
    disconnected: Vec<PeerId>,
}

impl<T: NetTransport> NetServer<T> {
    pub fn new(transport: T, config: ServerConfig) -> Self {
        Self {
            transport,
            config,
            map_name: "arena".to_string(),
            clients: BTreeMap::new(),
            newly_joined: Vec::new(),
            disconnected: Vec::new(),
        }
    }

    pub fn register_components(world: &mut ApproxWorld) {
        world.registry.register_component::<NetId>(TYPE_NET_ID);
    }

    pub fn client_peers(&self) -> Vec<PeerId> {
        self.clients.keys().copied().collect()
    }

    pub fn take_joined_peers(&mut self) -> Vec<PeerId> {
        std::mem::take(&mut self.newly_joined)
    }

    pub fn take_disconnected_peers(&mut self) -> Vec<PeerId> {
        std::mem::take(&mut self.disconnected)
    }

    /// Polls transport, handles `Hello`/`ClientInputs`/`Ping`/`Disconnect`, and evicts timed-out peers.
    pub fn poll_incoming(&mut self, world: &mut ApproxWorld, now_ms: u64) {
        self.transport.poll(now_ms);
        for (from, _channel, bytes) in self.transport.recv() {
            let Ok(msg) = NetMessage::decode(&bytes) else {
                continue;
            };
            if let Some(rec) = self.clients.get_mut(&from) {
                rec.last_heard_ms = now_ms;
            }
            match msg {
                NetMessage::Hello { session_nonce, .. } => {
                    let existing_nonce = self.clients.get(&from).map(|r| r.session_nonce);
                    let is_fresh_session = match existing_nonce {
                        None => true,
                        Some(prev_nonce) => prev_nonce != session_nonce,
                    };
                    if let Some(rec) = self.clients.get_mut(&from) {
                        rec.last_heard_ms = now_ms;
                        if is_fresh_session {
                            // Client restarted from the same address before timeout eviction:
                            // reset reliable sequence counters so Welcome & MapSnapshot aren't dropped.
                            self.transport.reset_peer_reliable(from);
                            rec.session_nonce = session_nonce;
                            rec.last_received_input_tick = TickId(0);
                        }
                    } else {
                        self.clients.insert(
                            from,
                            ClientRecord {
                                peer_id: from,
                                session_nonce,
                                last_received_input_tick: TickId(0),
                                last_heard_ms: now_ms,
                            },
                        );
                    }
                    if is_fresh_session {
                        self.newly_joined.push(from);
                    }
                    let welcome = NetMessage::Welcome {
                        peer_id: from,
                        server_tick: world.tick,
                        fixed_dt: world.timestep.fixed_dt,
                        map_name: self.map_name.clone(),
                    };
                    if let Ok(encoded) = welcome.encode() {
                        self.transport
                            .send(from, Channel::ReliableOrdered, encoded);
                    }
                }
                NetMessage::ClientInputs { inputs, .. } => {
                    let Some(rec) = self.clients.get_mut(&from) else {
                        continue;
                    };
                    let player = PlayerId(from.0);
                    let max_allowed_tick = world.tick.0.saturating_add(60);
                    for (tick, input) in inputs {
                        if tick.0 + 4 >= world.tick.0 && tick.0 <= max_allowed_tick {
                            world.input_log.record(tick, player, input);
                            if tick > rec.last_received_input_tick {
                                rec.last_received_input_tick = tick;
                            }
                        }
                    }
                }
                NetMessage::Ping { sent_ms } => {
                    let pong = NetMessage::Pong {
                        sent_ms,
                        server_tick: world.tick,
                    };
                    if let Ok(encoded) = pong.encode() {
                        self.transport
                            .send(from, Channel::UnreliableSnapshot, encoded);
                    }
                }
                NetMessage::Disconnect if self.clients.remove(&from).is_some() => {
                    self.transport.disconnect_peer(from);
                    self.disconnected.push(from);
                }
                _ => {}
            }
        }

        // Evict silent/crashed clients and release their transport retransmit/sequence state
        if self.config.peer_timeout_ms > 0 {
            let timeout = self.config.peer_timeout_ms;
            let timed_out: Vec<PeerId> = self
                .clients
                .iter()
                .filter(|(_, rec)| now_ms.saturating_sub(rec.last_heard_ms) > timeout)
                .map(|(&pid, _)| pid)
                .collect();
            for pid in timed_out {
                self.clients.remove(&pid);
                self.transport.disconnect_peer(pid);
                self.disconnected.push(pid);
            }
        }
    }

    /// Reliably sends a full map spawn list to a single newly-joined peer.
    pub fn send_map_snapshot_to(
        &mut self,
        peer: PeerId,
        server_tick: TickId,
        spawns: Vec<NetSpawnDesc>,
    ) {
        let msg = NetMessage::MapSnapshot {
            map_name: self.map_name.clone(),
            server_tick,
            spawns,
        };
        if let Ok(encoded) = msg.encode() {
            self.transport
                .send(peer, Channel::ReliableOrdered, encoded);
        }
    }

    /// Reliably broadcasts a map switch/reset to all connected clients.
    pub fn broadcast_map_reset(
        &mut self,
        map_name: impl Into<String>,
        server_tick: TickId,
        spawns: Vec<NetSpawnDesc>,
    ) {
        self.map_name = map_name.into();
        let msg = NetMessage::MapSnapshot {
            map_name: self.map_name.clone(),
            server_tick,
            spawns,
        };
        if let Ok(encoded) = msg.encode() {
            for &peer_id in self.clients.keys() {
                self.transport
                    .send(peer_id, Channel::ReliableOrdered, encoded.clone());
            }
        }
    }

    /// Reliably broadcasts a newly spawned entity to all clients.
    pub fn broadcast_spawn(&mut self, desc: NetSpawnDesc) {
        if let Ok(encoded) = NetMessage::EntitySpawn(desc).encode() {
            for &peer_id in self.clients.keys() {
                self.transport
                    .send(peer_id, Channel::ReliableOrdered, encoded.clone());
            }
        }
    }

    /// Reliably broadcasts an entity despawn to all clients.
    pub fn broadcast_despawn(&mut self, net_id: NetId) {
        if let Ok(encoded) = NetMessage::EntityDespawn(net_id).encode() {
            for &peer_id in self.clients.keys() {
                self.transport
                    .send(peer_id, Channel::ReliableOrdered, encoded.clone());
            }
        }
    }

    /// Broadcasts compact authoritative entity states in MTU-safe chunks at `snapshot_every_n_ticks`.
    pub fn broadcast_state_update(&mut self, server_tick: TickId, states: &[NetEntityState]) {
        if self.clients.is_empty() {
            return;
        }
        let step = self.config.snapshot_every_n_ticks.max(1);
        if !server_tick.0.is_multiple_of(step) {
            return;
        }

        if states.is_empty() {
            for rec in self.clients.values() {
                let msg = NetMessage::StateUpdate {
                    server_tick,
                    last_input_tick: rec.last_received_input_tick,
                    states: Vec::new(),
                };
                if let Ok(encoded) = msg.encode() {
                    self.transport
                        .send(rec.peer_id, Channel::UnreliableSnapshot, encoded);
                }
            }
            return;
        }

        let max_per_pkt = self.config.max_entities_per_packet.max(1);
        for rec in self.clients.values() {
            for chunk in states.chunks(max_per_pkt) {
                let msg = NetMessage::StateUpdate {
                    server_tick,
                    last_input_tick: rec.last_received_input_tick,
                    states: chunk.to_vec(),
                };
                if let Ok(encoded) = msg.encode() {
                    self.transport
                        .send(rec.peer_id, Channel::UnreliableSnapshot, encoded);
                }
            }
        }
    }

    /// Broadcasts state updates with optional spatial interest management: each peer only receives
    /// entities within `config.interest_radius` of its observer position (plus its own `NetId`).
    pub fn broadcast_state_update_with_interest(
        &mut self,
        server_tick: TickId,
        states: &[NetEntityState],
        peer_positions: &BTreeMap<PeerId, glam::Vec3>,
    ) {
        let Some(radius) = self.config.interest_radius else {
            self.broadcast_state_update(server_tick, states);
            return;
        };
        if self.clients.is_empty() {
            return;
        }
        let step = self.config.snapshot_every_n_ticks.max(1);
        if !server_tick.0.is_multiple_of(step) {
            return;
        }

        let r2 = radius * radius;
        let max_per_pkt = self.config.max_entities_per_packet.max(1);
        let mut filtered: Vec<NetEntityState> = Vec::with_capacity(states.len());
        for rec in self.clients.values() {
            filtered.clear();
            let observer = peer_positions.get(&rec.peer_id).copied();
            for &st in states {
                let is_self = st.net_id == NetId(rec.peer_id.0);
                let in_range = observer
                    .map(|obs| st.position().distance_squared(obs) <= r2)
                    .unwrap_or(true);
                if is_self || in_range {
                    filtered.push(st);
                }
            }
            if filtered.is_empty() {
                let msg = NetMessage::StateUpdate {
                    server_tick,
                    last_input_tick: rec.last_received_input_tick,
                    states: Vec::new(),
                };
                if let Ok(encoded) = msg.encode() {
                    self.transport
                        .send(rec.peer_id, Channel::UnreliableSnapshot, encoded);
                }
                continue;
            }
            for chunk in filtered.chunks(max_per_pkt) {
                let msg = NetMessage::StateUpdate {
                    server_tick,
                    last_input_tick: rec.last_received_input_tick,
                    states: chunk.to_vec(),
                };
                if let Ok(encoded) = msg.encode() {
                    self.transport
                        .send(rec.peer_id, Channel::UnreliableSnapshot, encoded);
                }
            }
        }
    }
}

/// Live client networking telemetry.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClientNetStats {
    pub connected: bool,
    pub peer_id: PeerId,
    pub rtt_ms: u64,
    pub jitter_ms: u64,
    pub interp_delay_ms: u64,
    pub last_server_tick: TickId,
    pub last_acked_input_tick: TickId,
    pub reconciles: u64,
    pub time_scale: f32,
}

/// Received map reset payload for the game layer to instantiate.
#[derive(Debug, Clone)]
pub struct IncomingMapReset {
    pub map_name: String,
    pub server_tick: TickId,
    pub spawns: Vec<NetSpawnDesc>,
}

/// High-ping-ready multiplayer client featuring:
/// - Adaptive Hermite + Slerp `SnapshotInterpolator` for remote players & physics bodies
/// - Zero-latency `LocalPredictor` + soft reconciliation + `ErrorSmoother` for the local player
/// - Smooth Time Dilation (`±3%`) to keep client input lead aligned with the server
pub struct NetClient<T: NetTransport> {
    pub transport: T,
    pub local_peer: Option<PeerId>,
    pub map_name: String,
    pub stats: ClientNetStats,
    pub clock: NetClock,
    pub interpolator: SnapshotInterpolator,
    pub predictor: LocalPredictor,
    pub prop_predictor: PropPredictor,
    pub error_smoother: ErrorSmoother,
    pub target_lead_ticks: i64,
    pub input_redundancy: u64,
    last_ping_ms: u64,
    last_hello_ms: u64,
    session_nonce: u64,
    client_name: String,
    pending_map_reset: Option<IncomingMapReset>,
    pending_spawns: Vec<NetSpawnDesc>,
    pending_despawns: Vec<NetId>,
    pending_local_reconcile: Option<(TickId, NetEntityState)>,
    pending_prop_reconciles: BTreeMap<NetId, (TickId, NetEntityState)>,
    predicted_props: BTreeSet<NetId>,
    auto_predict_player_archetype: Option<u16>,
    last_reconciled_server_tick: Option<TickId>,
    /// Optional explicit `NetId` for the local predicted entity (auto-detected from spawns or defaults to `NetId(peer_id.0)`).
    pub local_entity_net_id: Option<NetId>,
}

impl<T: NetTransport> NetClient<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            local_peer: None,
            map_name: String::new(),
            stats: ClientNetStats {
                time_scale: 1.0,
                ..Default::default()
            },
            clock: NetClock::new(1.0 / 60.0),
            interpolator: SnapshotInterpolator::new(48),
            predictor: LocalPredictor::new(128, 0.14),
            prop_predictor: PropPredictor::default(),
            error_smoother: ErrorSmoother::new(12.0),
            target_lead_ticks: 3,
            input_redundancy: 8,
            last_ping_ms: 0,
            last_hello_ms: 0,
            session_nonce: alloc_session_nonce(),
            client_name: "Player".to_string(),
            pending_map_reset: None,
            pending_spawns: Vec::new(),
            pending_despawns: Vec::new(),
            pending_local_reconcile: None,
            pending_prop_reconciles: BTreeMap::new(),
            predicted_props: BTreeSet::new(),
            auto_predict_player_archetype: None,
            last_reconciled_server_tick: None,
            local_entity_net_id: None,
        }
    }

    /// Explicitly binds which replicated `NetId` represents this client's locally predicted entity.
    pub fn set_local_net_id(&mut self, net_id: NetId) {
        self.local_entity_net_id = Some(net_id);
    }

    /// Automatically classifies dynamic non-player entities (`is_dynamic && archetype != player_archetype`)
    /// from incoming `MapSnapshot` / `EntitySpawn` messages as client-predicted props inside `poll()`.
    pub fn enable_prop_prediction(&mut self, player_archetype: u16) {
        self.auto_predict_player_archetype = Some(player_archetype);
    }

    /// Marks a dynamic prop `NetId` as locally simulated by Rapier on the client (reconciled
    /// via `PropPredictor` + `take_prop_reconciles` instead of delayed `SnapshotInterpolator`).
    pub fn set_prop_predicted(&mut self, net_id: NetId, predicted: bool) {
        if predicted {
            self.predicted_props.insert(net_id);
            self.interpolator.remove_entity(net_id);
        } else {
            self.predicted_props.remove(&net_id);
            self.prop_predictor.remove_entity(net_id);
            self.pending_prop_reconciles.remove(&net_id);
        }
    }

    /// Drains the latest authoritative states for locally predicted dynamic props.
    pub fn take_prop_reconciles(&mut self) -> Vec<(TickId, NetEntityState)> {
        std::mem::take(&mut self.pending_prop_reconciles)
            .into_values()
            .collect()
    }

    /// Returns the effective `NetId` used for local client-side prediction & reconciliation.
    pub fn effective_local_net_id(&self) -> Option<NetId> {
        self.local_entity_net_id
            .or_else(|| self.local_peer.map(|p| NetId(p.0)))
    }

    pub fn send_hello(&mut self, name: impl Into<String>) {
        self.client_name = name.into();
        let msg = NetMessage::Hello {
            client_name: self.client_name.clone(),
            session_nonce: self.session_nonce,
        };
        if let Ok(encoded) = msg.encode() {
            // Send over UnreliableInput (retried every 250ms while !connected) so a fast
            // reconnect from the same SocketAddr is never blocked by stale ReliableOrdered seq.
            self.transport
                .send(PeerId::SERVER, Channel::UnreliableInput, encoded);
        }
    }

    pub fn send_disconnect(&mut self) {
        if let Ok(encoded) = NetMessage::Disconnect.encode() {
            self.transport
                .send(PeerId::SERVER, Channel::ReliableOrdered, encoded);
        }
    }

    pub fn take_map_reset(&mut self) -> Option<IncomingMapReset> {
        self.pending_map_reset.take()
    }

    pub fn take_spawns(&mut self) -> Vec<NetSpawnDesc> {
        std::mem::take(&mut self.pending_spawns)
    }

    pub fn take_despawns(&mut self) -> Vec<NetId> {
        std::mem::take(&mut self.pending_despawns)
    }

    /// Evaluates the latest authoritative state for our local player.
    pub fn take_local_reconcile(&mut self) -> Option<ReconcileResult> {
        let (tick, state) = self.pending_local_reconcile.take()?;
        if self
            .last_reconciled_server_tick
            .is_some_and(|prev| tick <= prev)
        {
            return None;
        }
        self.last_reconciled_server_tick = Some(tick);
        let res = self.predictor.evaluate(tick, state);
        if !matches!(res, ReconcileResult::InSync) {
            self.stats.reconciles += 1;
        }
        Some(res)
    }

    /// Records the local player's input for `world.tick` and sends redundant trailing inputs.
    pub fn record_and_send_input(&mut self, world: &mut ApproxWorld, input: PlayerInput) {
        let Some(peer_id) = self.local_peer else {
            return;
        };
        let player = PlayerId(peer_id.0);
        world.input_log.record(world.tick, player, input);

        let inputs = world
            .input_log
            .recent_for_player(player, world.tick, self.input_redundancy);

        let msg = NetMessage::ClientInputs {
            ack_tick: self.stats.last_server_tick,
            inputs,
        };
        if let Ok(encoded) = msg.encode() {
            self.transport
                .send(PeerId::SERVER, Channel::UnreliableInput, encoded);
        }
    }

    /// Polls transport, updates clock/RTT/jitter, feeds `SnapshotInterpolator`, and queues
    /// spawns/despawns/map resets + local player reconciliation.
    pub fn poll(&mut self, world: &mut ApproxWorld, now_ms: u64) {
        self.transport.poll(now_ms);

        // Retry Hello every 250ms until Welcome arrives (handles starting client before server)
        if !self.stats.connected && now_ms.saturating_sub(self.last_hello_ms) >= 250 {
            self.last_hello_ms = now_ms;
            let name = self.client_name.clone();
            self.send_hello(name);
        }

        // Send Ping every 400ms for smooth RTT & jitter estimation
        if self.stats.connected && now_ms.saturating_sub(self.last_ping_ms) >= 400 {
            self.last_ping_ms = now_ms;
            if let Ok(encoded) = (NetMessage::Ping { sent_ms: now_ms }).encode() {
                self.transport
                    .send(PeerId::SERVER, Channel::UnreliableSnapshot, encoded);
            }
        }

        for (_from, _channel, bytes) in self.transport.recv() {
            let Ok(msg) = NetMessage::decode(&bytes) else {
                continue;
            };
            match msg {
                NetMessage::Welcome {
                    peer_id,
                    server_tick,
                    fixed_dt,
                    map_name,
                } => {
                    self.local_peer = Some(peer_id);
                    self.map_name = map_name;
                    self.stats.connected = true;
                    self.stats.peer_id = peer_id;
                    world.timestep.fixed_dt = fixed_dt;
                    world.timestep.time_scale = 1.0;
                    self.clock.fixed_dt = fixed_dt;
                    self.clock.reset(server_tick);
                    self.last_reconciled_server_tick = None;
                    world.tick = TickId(server_tick.0 + self.target_lead_ticks.max(0) as u64);
                }
                NetMessage::MapSnapshot {
                    map_name,
                    server_tick,
                    spawns,
                } => {
                    self.map_name = map_name.clone();
                    self.interpolator.clear();
                    self.predictor.clear();
                    self.prop_predictor.clear();
                    self.error_smoother.clear();
                    self.clock.reset(server_tick);
                    self.last_reconciled_server_tick = None;
                    self.pending_local_reconcile = None;
                    self.pending_prop_reconciles.clear();
                    self.predicted_props.clear();
                    if let Some(player_arch) = self.auto_predict_player_archetype {
                        for desc in &spawns {
                            if desc.is_dynamic && desc.archetype != player_arch {
                                self.predicted_props.insert(desc.net_id);
                            }
                        }
                    }
                    world.timestep.time_scale = 1.0;
                    if let Some(lp) = self.local_peer {
                        if let Some(owned) = spawns.iter().find(|s| s.owner == lp) {
                            self.local_entity_net_id = Some(owned.net_id);
                        }
                    }
                    world.tick = TickId(server_tick.0 + self.target_lead_ticks.max(0) as u64);
                    self.pending_map_reset = Some(IncomingMapReset {
                        map_name,
                        server_tick,
                        spawns,
                    });
                }
                NetMessage::EntitySpawn(desc) => {
                    if self.local_peer == Some(desc.owner) && desc.owner != PeerId::SERVER {
                        self.local_entity_net_id = Some(desc.net_id);
                    }
                    if let Some(player_arch) = self.auto_predict_player_archetype {
                        if desc.is_dynamic && desc.archetype != player_arch {
                            self.predicted_props.insert(desc.net_id);
                            self.interpolator.remove_entity(desc.net_id);
                        }
                    }
                    self.pending_spawns.push(desc);
                }
                NetMessage::EntityDespawn(net_id) => {
                    self.interpolator.remove_entity(net_id);
                    self.predicted_props.remove(&net_id);
                    self.prop_predictor.remove_entity(net_id);
                    self.pending_prop_reconciles.remove(&net_id);
                    self.pending_despawns.push(net_id);
                }
                NetMessage::Pong { sent_ms, .. } => {
                    let rtt = now_ms.saturating_sub(sent_ms) as f32;
                    self.clock.record_rtt(rtt);
                    self.stats.rtt_ms = self.clock.rtt_ms.round() as u64;
                    self.stats.jitter_ms = self.clock.jitter_ms.round() as u64;
                    self.stats.interp_delay_ms = self.clock.interp_delay_ms();
                }
                NetMessage::StateUpdate {
                    server_tick,
                    last_input_tick,
                    states,
                } => {
                    if server_tick > self.stats.last_server_tick {
                        self.stats.last_server_tick = server_tick;
                    }
                    if last_input_tick > self.stats.last_acked_input_tick {
                        self.stats.last_acked_input_tick = last_input_tick;
                    }
                    self.clock.observe_server_tick(server_tick);

                    // `server_tick` is already `RTT/2` old on arrival, and our `ClientInputs`
                    // need another `RTT/2` to reach the server -> target `RTT + 2` ticks of lead.
                    let tick_ms = (self.clock.fixed_dt * 1000.0).max(1.0);
                    let rtt_ticks = (self.clock.rtt_ms / tick_ms).ceil() as i64;
                    self.target_lead_ticks = (rtt_ticks + 2).clamp(2, 24);

                    let lead = world.tick.0 as i64 - server_tick.0 as i64;
                    let diff = lead - self.target_lead_ticks;
                    let time_scale = if diff.abs() > 24 {
                        // Recover immediately from huge window-drag / freeze stalls
                        world.tick = TickId(server_tick.0 + self.target_lead_ticks as u64);
                        self.predictor.clear();
                        1.0
                    } else if diff > 2 {
                        0.97
                    } else if diff < -2 {
                        1.03
                    } else if diff > 0 {
                        0.99
                    } else if diff < 0 {
                        1.01
                    } else {
                        1.0
                    };
                    world.timestep.time_scale = time_scale;
                    self.stats.time_scale = time_scale;

                    // Separate local predicted player & predicted props from remote interpolated entities
                    let local_net_id = self.effective_local_net_id();
                    let mut remote_states = Vec::with_capacity(states.len());
                    for st in states {
                        if Some(st.net_id) == local_net_id {
                            if self
                                .last_reconciled_server_tick
                                .is_none_or(|prev| server_tick > prev)
                            {
                                let replace = self
                                    .pending_local_reconcile
                                    .map(|(t, _)| server_tick >= t)
                                    .unwrap_or(true);
                                if replace {
                                    self.pending_local_reconcile = Some((server_tick, st));
                                }
                            }
                        } else if self.predicted_props.contains(&st.net_id) {
                            let replace = self
                                .pending_prop_reconciles
                                .get(&st.net_id)
                                .map(|(t, _)| server_tick >= *t)
                                .unwrap_or(true);
                            if replace {
                                self.pending_prop_reconciles
                                    .insert(st.net_id, (server_tick, st));
                            }
                        } else {
                            remote_states.push(st);
                        }
                    }
                    if !remote_states.is_empty() {
                        self.interpolator.push_states(server_tick, &remote_states);
                    }
                }
                _ => {}
            }
        }
    }

    /// Advances the interpolation clock & error smoother by `dt` and returns smooth sampled
    /// states for all remote players and non-predicted entities.
    pub fn sample_remote_entities(&mut self, dt: f32) -> Vec<SampledEntityState> {
        self.clock.advance(dt);
        self.error_smoother.decay(dt);
        self.stats.interp_delay_ms = self.clock.interp_delay_ms();
        let local_nid = self.effective_local_net_id();
        let mut samples = self
            .interpolator
            .sample(self.clock.render_tick, self.clock.fixed_dt);
        samples.retain(|s| {
            Some(s.net_id) != local_nid && !self.predicted_props.contains(&s.net_id)
        });
        samples
    }
}

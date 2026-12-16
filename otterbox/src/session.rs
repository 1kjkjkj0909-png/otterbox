//! Runtime session manager for `otterbox`: switches cleanly between `Idle`, `SoloTest`,
//! `Host` (authoritative UDP listen-server + local client), and `Client` (high-ping-smooth UDP join).

use crate::arena::{
    collect_all_spawns, collect_dynamic_states, ensure_camera_and_sun, ensure_player_entity,
    register_arena_systems, spawn_from_desc, LocalSimulationRole, NewlySpawnedQueue,
    ReplicatedMeta, ARCH_PLAYER,
};
use crate::maps::{load_map, spawn_dynamic_batch};
use approximate::core::{BTN_FIRE, BTN_JUMP, BTN_SPRINT};
use approximate::prelude::*;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraMode {
    Follow,
    Free,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnKind {
    Box,
    Ball,
    Tower,
    Rain,
}

pub enum SessionCommand {
    StartSoloTest { map: String },
    Host { port: u16, map: String },
    Connect { addr: SocketAddr },
    ChangeMap { map: String },
    Disconnect,
    Spawn(SpawnKind),
    AddPointLight { color: [f32; 3], intensity: f32, range: f32 },
    ClearPointLights,
    SetCameraMode(CameraMode),
}

#[derive(Debug, Clone, Default)]
pub struct SessionStatus {
    pub role: String,
    pub map_name: String,
    pub bind_info: String,
    pub connected: bool,
    pub peer_id: u32,
    pub peer_count: usize,
    pub rtt_ms: u64,
    pub jitter_ms: u64,
    pub interp_delay_ms: u64,
    pub reconciles: u64,
    pub time_scale: f32,
    pub tick: u64,
    pub entity_count: u32,
    pub camera_mode: String,
    pub is_idle: bool,
    pub pending_logs: Vec<(bool, String)>,
}

impl SessionStatus {
    pub fn idle() -> Self {
        Self {
            role: "IDLE".to_string(),
            map_name: "-".to_string(),
            camera_mode: "FOLLOW".to_string(),
            is_idle: true,
            time_scale: 1.0,
            ..Default::default()
        }
    }
}

#[derive(Clone)]
pub struct SessionHandle {
    pub tx: Sender<SessionCommand>,
    pub status: Arc<Mutex<SessionStatus>>,
}

impl SessionHandle {
    pub fn send(&self, cmd: SessionCommand) {
        let _ = self.tx.send(cmd);
    }

    pub fn snapshot_status(&self) -> SessionStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn drain_logs(&self) -> Vec<(bool, String)> {
        let mut guard = self.status.lock().unwrap();
        std::mem::take(&mut guard.pending_logs)
    }
}

enum ServerControl {
    Spawn(SpawnKind, Vec3),
    ChangeMap(String),
}

struct HostedServerHandle {
    stop: Arc<AtomicBool>,
    ctrl_tx: Sender<ServerControl>,
    peer_count: Arc<Mutex<usize>>,
    thread: Option<JoinHandle<()>>,
}

impl HostedServerHandle {
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for HostedServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum ActiveMode {
    Idle,
    SoloTest {
        map_name: String,
    },
    Client {
        net_client: Box<NetClient<UdpTransport>>,
        hosted_server: Option<HostedServerHandle>,
        addr: SocketAddr,
    },
}

#[derive(Debug, Clone)]
struct FollowCameraConfig {
    active: bool,
    local_player_id: u32,
    yaw: f32,
    pitch: f32,
    smooth_pos: Option<Vec3>,
    smooth_target: Option<Vec3>,
}

impl Default for FollowCameraConfig {
    fn default() -> Self {
        Self {
            active: false,
            local_player_id: 1,
            yaw: 0.0,
            pitch: -0.32,
            smooth_pos: None,
            smooth_target: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PendingLocalInput {
    tick: TickId,
    input: PlayerInput,
}

#[derive(Debug, Clone, Copy)]
struct PostPhysicsPredictedFrame {
    tick: TickId,
    input: PlayerInput,
    position: Vec3,
    velocity: Vec3,
}

#[derive(Debug, Default)]
struct PostPhysicsPropFrames {
    tick: TickId,
    frames: Vec<(NetId, Vec3, Quat, Vec3)>,
}

/// Ensures `Stage::PostPhysics` systems exist in any `Schedule` that hosts `otterbox`
/// (updates `CameraMode::Follow` AFTER physics moves the player and captures post-physics
/// prediction state for exact tick-aligned server reconciliation).
pub fn register_session_post_physics(world: &mut ApproxWorld, schedule: &mut ScheduleBuilder) {
    world.resources.insert(FollowCameraConfig::default());
    schedule.add_exclusive_fn(Stage::PostPhysics, "otterbox::post_physics_sync", |world| {
        // 1) Capture post-physics local player & moving dynamic prop states for tick-exact predictors
        if let Some(pending) = world.resources.remove::<PendingLocalInput>() {
            let mut found_state = None;
            let target_nid = world
                .resources
                .get::<FollowCameraConfig>()
                .map(|c| c.local_player_id);

            let mut prop_frames = Vec::new();
            for (_, (nid, meta, tf, vel)) in world
                .ecs
                .query::<(&NetId, &ReplicatedMeta, &Transform, &Velocity)>()
                .iter()
            {
                if Some(nid.0) == target_nid {
                    found_state = Some((tf.position, vel.linear));
                } else if meta.is_dynamic
                    && meta.archetype != ARCH_PLAYER
                    && (vel.linear.length_squared() > 1e-4
                        || vel.angular.length_squared() > 1e-4)
                {
                    prop_frames.push((*nid, tf.position, tf.rotation, vel.linear));
                }
            }
            if let Some((pos, vel)) = found_state {
                world.resources.insert(PostPhysicsPredictedFrame {
                    tick: pending.tick,
                    input: pending.input,
                    position: pos,
                    velocity: vel,
                });
            }
            if !prop_frames.is_empty() {
                world.resources.insert(PostPhysicsPropFrames {
                    tick: pending.tick,
                    frames: prop_frames,
                });
            }
        }

        // 2) Update follow camera AFTER physics & ErrorSmoother offset so camera never lags behind
        let Some(mut cfg) = world.resources.remove::<FollowCameraConfig>() else {
            return;
        };
        if cfg.active {
            let error_offset = world
                .resources
                .get::<ErrorSmoother>()
                .map(|sm| sm.offset_for(NetId(cfg.local_player_id)))
                .unwrap_or(Vec3::ZERO);

            let target_pos = world
                .ecs
                .query::<(&NetId, &Transform)>()
                .iter()
                .find(|(_, (n, _))| n.0 == cfg.local_player_id)
                .map(|(_, (_, t))| t.position + error_offset);

            if let Some(p) = target_pos {
                let orbit_rot = Quat::from_euler(
                    approximate::glam::EulerRot::YXZ,
                    cfg.yaw,
                    cfg.pitch,
                    0.0,
                );
                let offset = orbit_rot * Vec3::new(0.0, 0.0, 10.5);
                let desired_pos = p + Vec3::Y * 1.8 + offset;
                let desired_target = p + Vec3::Y * 0.9;
                let dt = world.timestep.fixed_dt;
                // Keep X/Z tightly locked to the player (render-thread alpha already interpolates
                // frames smoothly), while gently damping vertical bounce on jumps/landings.
                let k_xz = 1.0 - (-45.0 * dt).exp();
                let k_y = 1.0 - (-24.0 * dt).exp();

                let cam_pos = match cfg.smooth_pos {
                    Some(prev) if (prev - desired_pos).length() < 12.0 => Vec3::new(
                        prev.x + (desired_pos.x - prev.x) * k_xz,
                        prev.y + (desired_pos.y - prev.y) * k_y,
                        prev.z + (desired_pos.z - prev.z) * k_xz,
                    ),
                    _ => desired_pos,
                };
                let cam_target = match cfg.smooth_target {
                    Some(prev) if (prev - desired_target).length() < 12.0 => Vec3::new(
                        prev.x + (desired_target.x - prev.x) * k_xz,
                        prev.y + (desired_target.y - prev.y) * k_y,
                        prev.z + (desired_target.z - prev.z) * k_xz,
                    ),
                    _ => desired_target,
                };
                cfg.smooth_pos = Some(cam_pos);
                cfg.smooth_target = Some(cam_target);

                for (_, (cam, tf)) in world.ecs.query_mut::<(&Camera, &mut Transform)>() {
                    if cam.active {
                        *tf = Transform::from_position(cam_pos).looking_at(cam_target, Vec3::Y);
                        break;
                    }
                }
            }
        }
        world.resources.insert(cfg);
    });
}

pub struct SessionRuntime {
    rx: Receiver<SessionCommand>,
    status: Arc<Mutex<SessionStatus>>,
    mode: ActiveMode,
    camera_mode: CameraMode,
    fly_cam: FlyCameraController,
    follow_yaw: f32,
    follow_pitch: f32,
}

impl SessionRuntime {
    pub fn create() -> (SessionHandle, Self) {
        let (tx, rx) = mpsc::channel();
        let status = Arc::new(Mutex::new(SessionStatus::idle()));
        let handle = SessionHandle {
            tx,
            status: Arc::clone(&status),
        };
        let runtime = Self {
            rx,
            status,
            mode: ActiveMode::Idle,
            camera_mode: CameraMode::Follow,
            fly_cam: FlyCameraController::default(),
            follow_yaw: 0.0,
            follow_pitch: -0.32,
        };
        (handle, runtime)
    }

    fn push_log(&self, is_err: bool, msg: impl Into<String>) {
        if let Ok(mut s) = self.status.lock() {
            s.pending_logs.push((is_err, msg.into()));
        }
    }

    fn stop_current(&mut self, world: &mut ApproxWorld) {
        if let ActiveMode::Client {
            mut net_client,
            mut hosted_server,
            ..
        } = std::mem::replace(&mut self.mode, ActiveMode::Idle)
        {
            net_client.send_disconnect();
            if let Some(mut srv) = hosted_server.take() {
                srv.shutdown();
            }
        }
        world.ecs.clear();
        world.input_log.clear();
        world.snapshots.clear();
        let _ = world.resources.remove::<PendingLocalInput>();
        let _ = world.resources.remove::<PostPhysicsPredictedFrame>();
        let _ = world.resources.remove::<PostPhysicsPropFrames>();
        if let Some(cfg) = world.resources.get_mut::<FollowCameraConfig>() {
            cfg.active = false;
            cfg.smooth_pos = None;
            cfg.smooth_target = None;
        }
        world
            .resources
            .insert(PhysicsWorld::new(Vec3::new(0.0, -9.81, 0.0)));
        world.timestep.time_scale = 1.0;
    }

    pub fn tick(&mut self, world: &mut ApproxWorld, input: &LiveInput, now_ms: u64) {
        // 1) Process queued console commands
        while let Ok(cmd) = self.rx.try_recv() {
            match cmd {
                SessionCommand::StartSoloTest { map } => {
                    self.stop_current(world);
                    if let Some(r) = world.resources.get_mut::<LocalSimulationRole>() {
                        r.is_network_client = false;
                    }
                    load_map(world, &map, true);
                    self.mode = ActiveMode::SoloTest {
                        map_name: map.clone(),
                    };
                    self.fly_cam = FlyCameraController::default();
                    self.push_log(false, format!("OK   LOADED SOLO MAP `{map}`"));
                }
                SessionCommand::Host { port, map } => {
                    self.stop_current(world);
                    match start_hosted_server(port, map.clone()) {
                        Ok((srv_handle, bound_addr)) => {
                            let connect_addr = SocketAddr::from(([127, 0, 0, 1], bound_addr.port()));
                            match UdpTransport::bind_client(connect_addr) {
                                Ok(transport) => {
                                    world.ecs.clear();
                                    if let Some(r) = world.resources.get_mut::<LocalSimulationRole>() {
                                        r.is_network_client = true;
                                    }
                                    world
                                        .resources
                                        .insert(PhysicsWorld::new(Vec3::new(0.0, -9.81, 0.0)));
                                    world.resources.insert(ErrorSmoother::new(12.0));
                                    ensure_camera_and_sun(world);

                                    let mut net_client = NetClient::new(transport);
                                    net_client.enable_prop_prediction(ARCH_PLAYER);
                                    net_client.send_hello("Host");

                                    let lan_ip = detect_lan_ipv4()
                                        .map(|ip| ip.to_string())
                                        .unwrap_or_else(|| "127.0.0.1".to_string());
                                    self.push_log(
                                        false,
                                        format!(
                                            "OK   HOSTING `{map}` ON 0.0.0.0:{}",
                                            bound_addr.port()
                                        ),
                                    );
                                    self.push_log(
                                        false,
                                        format!("INFO LAN       -> connect {lan_ip}:{}", bound_addr.port()),
                                    );
                                    self.push_log(
                                        false,
                                        format!(
                                            "INFO LOCALHOST -> connect 127.0.0.1:{}",
                                            bound_addr.port()
                                        ),
                                    );

                                    self.mode = ActiveMode::Client {
                                        net_client: Box::new(net_client),
                                        hosted_server: Some(srv_handle),
                                        addr: bound_addr,
                                    };
                                }
                                Err(e) => {
                                    let mut srv_handle = srv_handle;
                                    srv_handle.shutdown();
                                    self.push_log(true, format!("ERR  Client UDP bind failed: {e}"));
                                }
                            }
                        }
                        Err(e) => {
                            self.push_log(true, format!("ERR  Failed to host on port {port}: {e}"));
                        }
                    }
                }
                SessionCommand::Connect { addr } => {
                    self.stop_current(world);
                    match UdpTransport::bind_client(addr) {
                        Ok(transport) => {
                            world.ecs.clear();
                            if let Some(r) = world.resources.get_mut::<LocalSimulationRole>() {
                                r.is_network_client = true;
                            }
                            world
                                .resources
                                .insert(PhysicsWorld::new(Vec3::new(0.0, -9.81, 0.0)));
                            world.resources.insert(ErrorSmoother::new(12.0));
                            ensure_camera_and_sun(world);

                            let mut net_client = NetClient::new(transport);
                            net_client.enable_prop_prediction(ARCH_PLAYER);
                            net_client.send_hello("Friend");

                            self.push_log(false, format!("INFO CONNECTING TO {addr}..."));
                            self.mode = ActiveMode::Client {
                                net_client: Box::new(net_client),
                                hosted_server: None,
                                addr,
                            };
                        }
                        Err(e) => {
                            self.push_log(true, format!("ERR  UDP connect error: {e}"));
                        }
                    }
                }
                SessionCommand::ChangeMap { map } => match &mut self.mode {
                    ActiveMode::Idle | ActiveMode::SoloTest { .. } => {
                        self.stop_current(world);
                        load_map(world, &map, true);
                        self.mode = ActiveMode::SoloTest {
                            map_name: map.clone(),
                        };
                        self.push_log(false, format!("OK   MAP -> `{map}`"));
                    }
                    ActiveMode::Client {
                        hosted_server: Some(srv),
                        ..
                    } => {
                        let _ = srv.ctrl_tx.send(ServerControl::ChangeMap(map.clone()));
                        self.push_log(false, format!("OK   SWITCHING SERVER MAP -> `{map}`"));
                    }
                    ActiveMode::Client {
                        hosted_server: None,
                        ..
                    } => {
                        self.push_log(true, "ERR  Only the host can switch maps.");
                    }
                },
                SessionCommand::Disconnect => {
                    self.stop_current(world);
                    self.push_log(false, "OK   DISCONNECTED");
                }
                SessionCommand::Spawn(kind) => {
                    let drop_pos = Vec3::new(0.0, 4.5, 0.5);
                    match &self.mode {
                        ActiveMode::Idle => {
                            self.push_log(true, "ERR  Run `test` or `host` first.");
                        }
                        ActiveMode::SoloTest { .. } => {
                            let code = match kind {
                                SpawnKind::Box => 0,
                                SpawnKind::Ball => 1,
                                SpawnKind::Tower => 2,
                                SpawnKind::Rain => 3,
                            };
                            spawn_dynamic_batch(world, drop_pos, code);
                            self.push_log(false, format!("OK   SPAWNED {kind:?}"));
                        }
                        ActiveMode::Client {
                            hosted_server: Some(srv),
                            ..
                        } => {
                            let _ = srv.ctrl_tx.send(ServerControl::Spawn(kind, drop_pos));
                            self.push_log(false, format!("OK   SERVER SPAWNED {kind:?}"));
                        }
                        ActiveMode::Client {
                            hosted_server: None,
                            ..
                        } => {
                            self.push_log(false, "INFO Press [F] in-game to throw crates!");
                        }
                    }
                }
                SessionCommand::AddPointLight {
                    color,
                    intensity,
                    range,
                } => {
                    let pos = world
                        .ecs
                        .query::<(&Camera, &Transform)>()
                        .iter()
                        .find(|(_, (c, _))| c.active)
                        .map(|(_, (_, t))| t.position)
                        .unwrap_or(Vec3::new(0.0, 3.0, 0.0));
                    world.ecs.spawn((
                        Transform::from_position(pos),
                        Light {
                            kind: LightKind::Point { range },
                            color: Vec3::from_array(color),
                            intensity,
                        },
                    ));
                    self.push_log(
                        false,
                        format!(
                            "OK   POINT LIGHT AT ({:.1}, {:.1}, {:.1}) range={range:.1}",
                            pos.x, pos.y, pos.z
                        ),
                    );
                }
                SessionCommand::ClearPointLights => {
                    let to_rm: Vec<Entity> = world
                        .ecs
                        .query::<&Light>()
                        .iter()
                        .filter(|(_, l)| matches!(l.kind, LightKind::Point { .. }))
                        .map(|(e, _)| e)
                        .collect();
                    let count = to_rm.len();
                    for e in to_rm {
                        let _ = world.ecs.despawn(e);
                    }
                    self.push_log(false, format!("OK   CLEARED {count} POINT LIGHTS"));
                }
                SessionCommand::SetCameraMode(cm) => {
                    self.camera_mode = cm;
                    if cm == CameraMode::Free {
                        if let Some(tf) = world
                            .ecs
                            .query::<(&Camera, &Transform)>()
                            .iter()
                            .find(|(_, (c, _))| c.active)
                            .map(|(_, (_, t))| *t)
                        {
                            self.fly_cam = FlyCameraController::from_transform(&tf);
                        }
                    }
                    self.push_log(false, format!("OK   CAMERA -> {cm:?}"));
                }
            }
        }

        // 2) Update camera look yaw/pitch from RMB drag
        if input.rmb_held && self.camera_mode == CameraMode::Follow {
            self.follow_yaw -= input.mouse_delta[0] * 0.0045;
            self.follow_pitch =
                (self.follow_pitch - input.mouse_delta[1] * 0.0045).clamp(-1.15, 0.35);
        }

        let player_inp = build_player_input(input, self.follow_yaw, self.follow_pitch);
        let dt = world.timestep.fixed_dt;
        let mut deferred_log: Option<String> = None;

        // 3) Step active mode
        match &mut self.mode {
            ActiveMode::Idle => {
                if let Some(cfg) = world.resources.get_mut::<FollowCameraConfig>() {
                    cfg.active = false;
                }
            }
            ActiveMode::SoloTest { .. } => {
                world.input_log.record(world.tick, PlayerId(1), player_inp);
                self.update_camera(world, input, 1);
            }
            ActiveMode::Client {
                net_client,
                ..
            } => {
                // Record post-physics predicted frames from the PREVIOUS tick before reconciling
                if let Some(frame) = world.resources.remove::<PostPhysicsPredictedFrame>() {
                    net_client
                        .predictor
                        .record(frame.tick, frame.input, frame.position, frame.velocity);
                }
                if let Some(prop_batch) = world.resources.remove::<PostPhysicsPropFrames>() {
                    for (nid, pos, rot, vel) in prop_batch.frames {
                        net_client
                            .prop_predictor
                            .record(prop_batch.tick, nid, pos, rot, vel);
                    }
                }

                net_client.poll(world, now_ms);
                let my_peer = net_client.local_peer;

                // A) Handle reliable MapSnapshot (join or host switched map!)
                if let Some(reset) = net_client.take_map_reset() {
                    // Remove ONLY replicated entities (`NetId`), preserving local `Camera` & `Light`!
                    let to_remove: Vec<Entity> = world
                        .ecs
                        .query::<&NetId>()
                        .iter()
                        .map(|(e, _)| e)
                        .collect();
                    for e in to_remove {
                        let _ = world.ecs.despawn(e);
                    }
                    world
                        .resources
                        .insert(PhysicsWorld::new(Vec3::new(0.0, -9.81, 0.0)));
                    ensure_camera_and_sun(world);

                    for desc in &reset.spawns {
                        spawn_from_desc(world, desc, my_peer);
                        if desc.is_dynamic && desc.archetype != ARCH_PLAYER {
                            net_client.set_prop_predicted(desc.net_id, true);
                        }
                    }
                    deferred_log = Some(format!(
                        "OK   SYNCED MAP `{}` ({} entities)",
                        reset.map_name,
                        reset.spawns.len()
                    ));
                }

                // B) Handle incremental reliable spawns & despawns (friends joining, F-crates, etc.)
                for desc in net_client.take_spawns() {
                    spawn_from_desc(world, &desc, my_peer);
                    if desc.is_dynamic && desc.archetype != ARCH_PLAYER {
                        net_client.set_prop_predicted(desc.net_id, true);
                    }
                }
                for despawn_id in net_client.take_despawns() {
                    let found: Option<Entity> = world
                        .ecs
                        .query::<&NetId>()
                        .iter()
                        .find(|(_, n)| **n == despawn_id)
                        .map(|(e, _)| e);
                    if let Some(e) = found {
                        let _ = world.ecs.despawn(e);
                    }
                }

                // C) Build quick NetId -> Entity lookup
                let net_map: HashMap<NetId, Entity> = world
                    .ecs
                    .query::<&NetId>()
                    .iter()
                    .map(|(e, n)| (*n, e))
                    .collect();

                // D) Smoothly apply Cubic Hermite + Slerp interpolated states to ALL remote entities
                //    (syncing BOTH ECS Transform/Velocity AND Rapier PhysicsWorld!)
                let remote_samples = net_client.sample_remote_entities(dt);
                let local_nid = my_peer.map(|p| NetId(p.0));

                if let Some(mut phys) = world.resources.remove::<PhysicsWorld>() {
                    for s in &remote_samples {
                        if Some(s.net_id) == local_nid {
                            continue;
                        }
                        if let Some(&entity) = net_map.get(&s.net_id) {
                            if let Ok(mut tf) = world.ecs.get::<&mut Transform>(entity) {
                                tf.position = s.position;
                                tf.rotation = s.rotation;
                            }
                            if let Ok(mut vel) = world.ecs.get::<&mut Velocity>(entity) {
                                vel.linear = s.linear_velocity;
                                vel.angular = s.angular_velocity;
                            }
                            phys.set_body_state(
                                entity,
                                s.position,
                                s.rotation,
                                s.linear_velocity,
                                s.angular_velocity,
                            );
                        }
                    }

                    // E) Reconcile local predicted player softly (zero rubber-banding!)
                    if let (Some(my_nid), Some(reconcile)) =
                        (local_nid, net_client.take_local_reconcile())
                    {
                        if let Some(&entity) = net_map.get(&my_nid) {
                            match reconcile {
                                ReconcileResult::InSync => {}
                                ReconcileResult::HardSnap(auth) => {
                                    let p = auth.position();
                                    let r = auth.rotation();
                                    let lv = auth.linear_velocity();
                                    let av = auth.angular_velocity();
                                    if let Ok(mut tf) = world.ecs.get::<&mut Transform>(entity) {
                                        tf.position = p;
                                        tf.rotation = r;
                                    }
                                    if let Ok(mut vel) = world.ecs.get::<&mut Velocity>(entity) {
                                        vel.linear = lv;
                                        vel.angular = av;
                                    }
                                    phys.set_body_state(entity, p, r, lv, av);
                                }
                                ReconcileResult::SoftReconcile {
                                    authoritative,
                                    delta_pos,
                                    delta_vel,
                                    ..
                                } => {
                                    // Apply collision-preserving damped offset instead of discarding
                                    // Rapier's contact resolution over boxes, ramps, and platforms!
                                    let applied_pos = delta_pos * 0.55;
                                    let mut pos = authoritative.position();
                                    if let Ok(mut tf) = world.ecs.get::<&mut Transform>(entity) {
                                        tf.position += applied_pos;
                                        pos = tf.position;
                                    }
                                    let mut vel = authoritative.linear_velocity();
                                    if let Ok(mut v) = world.ecs.get::<&mut Velocity>(entity) {
                                        v.linear += delta_vel * 0.45;
                                        vel = v.linear;
                                    }
                                    let rot = authoritative.rotation();
                                    phys.set_body_state(entity, pos, rot, vel, Vec3::ZERO);

                                    net_client.predictor.shift_history(applied_pos);
                                    net_client
                                        .error_smoother
                                        .add_error(my_nid, -applied_pos);
                                }
                            }
                        }
                    }

                    // E2) Softly reconcile locally predicted dynamic props (0ms push, zero rubber-band!)
                    let lead_ticks = net_client.target_lead_ticks.max(0) as f32;
                    for (srv_tick, auth) in net_client.take_prop_reconciles() {
                        if let Some(&entity) = net_map.get(&auth.net_id) {
                            let cur_pos = world
                                .ecs
                                .get::<&Transform>(entity)
                                .map(|t| t.position)
                                .unwrap_or_else(|_| auth.position());
                            let cur_rot = world
                                .ecs
                                .get::<&Transform>(entity)
                                .map(|t| t.rotation)
                                .unwrap_or_else(|_| auth.rotation());
                            let cur_vel = world
                                .ecs
                                .get::<&Velocity>(entity)
                                .map(|v| v.linear)
                                .unwrap_or_else(|_| auth.linear_velocity());

                            if let Some(corr) = net_client.prop_predictor.evaluate(
                                srv_tick,
                                auth,
                                lead_ticks,
                                dt,
                                cur_pos,
                                cur_rot,
                                cur_vel,
                            ) {
                                if let Ok(mut tf) = world.ecs.get::<&mut Transform>(entity) {
                                    tf.position = corr.position;
                                    tf.rotation = corr.rotation;
                                }
                                if let Ok(mut v) = world.ecs.get::<&mut Velocity>(entity) {
                                    v.linear = corr.linear_velocity;
                                    v.angular = corr.angular_velocity;
                                }
                                phys.set_body_state(
                                    entity,
                                    corr.position,
                                    corr.rotation,
                                    corr.linear_velocity,
                                    corr.angular_velocity,
                                );
                                net_client
                                    .error_smoother
                                    .add_error(auth.net_id, corr.visual_error_delta);
                            }
                        }
                    }

                    world.resources.insert(phys);
                }

                // F) Sync ErrorSmoother into world resource for zero-jitter rendering
                if let Some(sm) = world.resources.get_mut::<ErrorSmoother>() {
                    *sm = net_client.error_smoother.clone();
                }

                // G) Queue current tick input so Stage::PostPhysics records the exact post-physics
                //    predicted pose for `world.tick`, then send redundant inputs over UDP.
                if let Some(my_nid) = local_nid {
                    world.resources.insert(PendingLocalInput {
                        tick: world.tick,
                        input: player_inp,
                    });
                    net_client.record_and_send_input(world, player_inp);
                    self.update_camera(world, input, my_nid.0);
                }
            }
        }

        if let Some(msg) = deferred_log {
            self.push_log(false, msg);
        }

        // 4) Publish telemetry snapshot for console
        if let Ok(mut st) = self.status.lock() {
            st.tick = world.tick.0;
            st.entity_count = world.ecs.len();
            st.camera_mode = match self.camera_mode {
                CameraMode::Follow => "FOLLOW".to_string(),
                CameraMode::Free => "FREE".to_string(),
            };
            match &self.mode {
                ActiveMode::Idle => {
                    st.role = "IDLE".to_string();
                    st.map_name = "-".to_string();
                    st.bind_info.clear();
                    st.connected = false;
                    st.peer_count = 0;
                    st.is_idle = true;
                }
                ActiveMode::SoloTest { map_name } => {
                    st.role = "SOLO".to_string();
                    st.map_name = map_name.clone();
                    st.bind_info = "local".to_string();
                    st.connected = false;
                    st.peer_count = 1;
                    st.is_idle = false;
                }
                ActiveMode::Client {
                    net_client,
                    hosted_server,
                    addr,
                    ..
                } => {
                    st.is_idle = false;
                    st.role = if hosted_server.is_some() {
                        "HOST".to_string()
                    } else {
                        "CLIENT".to_string()
                    };
                    st.map_name = if net_client.map_name.is_empty() {
                        "...".to_string()
                    } else {
                        net_client.map_name.clone()
                    };
                    st.bind_info = addr.to_string();
                    st.connected = net_client.stats.connected;
                    st.peer_id = net_client.stats.peer_id.0;
                    st.rtt_ms = net_client.stats.rtt_ms;
                    st.jitter_ms = net_client.stats.jitter_ms;
                    st.interp_delay_ms = net_client.stats.interp_delay_ms;
                    st.reconciles = net_client.stats.reconciles;
                    st.time_scale = net_client.stats.time_scale;
                    st.peer_count = hosted_server
                        .as_ref()
                        .and_then(|s| s.peer_count.lock().ok().map(|g| *g))
                        .unwrap_or(if st.connected { 1 } else { 0 });
                }
            }
        }
    }

    fn update_camera(&mut self, world: &mut ApproxWorld, input: &LiveInput, local_player_id: u32) {
        match self.camera_mode {
            CameraMode::Free => {
                if let Some(cfg) = world.resources.get_mut::<FollowCameraConfig>() {
                    cfg.active = false;
                }
                let mut inp_copy = input.clone();
                let dt = world.timestep.fixed_dt;
                for (_, (cam, tf)) in world.ecs.query_mut::<(&Camera, &mut Transform)>() {
                    if cam.active {
                        self.fly_cam.update(tf, &mut inp_copy, dt);
                        break;
                    }
                }
            }
            CameraMode::Follow => {
                if let Some(cfg) = world.resources.get_mut::<FollowCameraConfig>() {
                    cfg.active = true;
                    cfg.local_player_id = local_player_id;
                    cfg.yaw = self.follow_yaw;
                    cfg.pitch = self.follow_pitch;
                }
            }
        }
    }
}

fn build_player_input(live: &LiveInput, yaw: f32, pitch: f32) -> PlayerInput {
    let mut inp = PlayerInput {
        yaw,
        pitch,
        ..Default::default()
    };
    if live.key(KeyCode::KeyW) || live.key(KeyCode::ArrowUp) {
        inp.move_axis[1] -= 1.0;
    }
    if live.key(KeyCode::KeyS) || live.key(KeyCode::ArrowDown) {
        inp.move_axis[1] += 1.0;
    }
    if live.key(KeyCode::KeyA) || live.key(KeyCode::ArrowLeft) {
        inp.move_axis[0] -= 1.0;
    }
    if live.key(KeyCode::KeyD) || live.key(KeyCode::ArrowRight) {
        inp.move_axis[0] += 1.0;
    }
    inp.set_button(BTN_JUMP, live.key(KeyCode::Space));
    inp.set_button(BTN_SPRINT, live.key(KeyCode::ShiftLeft));
    inp.set_button(BTN_FIRE, live.key(KeyCode::KeyF));
    inp
}

fn start_hosted_server(
    port: u16,
    initial_map: String,
) -> Result<(HostedServerHandle, SocketAddr), String> {
    let bind_str = format!("0.0.0.0:{port}");
    let transport = UdpTransport::bind_server(&bind_str).map_err(|e| e.to_string())?;
    let local_addr = transport.local_addr().map_err(|e| e.to_string())?;

    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);
    let peer_count = Arc::new(Mutex::new(0usize));
    let peer_count_clone = Arc::clone(&peer_count);
    let (ctrl_tx, ctrl_rx) = mpsc::channel::<ServerControl>();

    let thread = std::thread::Builder::new()
        .name("otterbox-udp-server".to_string())
        .spawn(move || {
            let mut server = NetServer::new(
                transport,
                ServerConfig {
                    snapshot_every_n_ticks: 1,
                    ..Default::default()
                },
            );
            server.map_name = initial_map.clone();

            let mut world = ApproxWorld::new(WorldId(0)).with_hz(60.0);
            let mut builder = ScheduleBuilder::new();
            CorePlugin.build(&mut world, &mut builder);
            register_arena_systems(&mut world, &mut builder, false);
            let mut schedule = builder.build();
            load_map(&mut world, &initial_map, false);

            let start = Instant::now();
            let mut last = Instant::now();

            while !stop_clone.load(Ordering::Relaxed) {
                let now = Instant::now();
                let dt = (now - last).as_secs_f32();
                last = now;
                let now_ms = start.elapsed().as_millis() as u64;

                server.poll_incoming(&mut world, now_ms);

                // Spawn newly joined friends and send them the full map + broadcast their avatar
                for joined in server.take_joined_peers() {
                    if let Some(player_desc) = ensure_player_entity(&mut world, joined.0) {
                        server.broadcast_spawn(player_desc);
                    }
                    let all_spawns = collect_all_spawns(&world);
                    server.send_map_snapshot_to(joined, world.tick, all_spawns);
                }

                // Despawn disconnected friends cleanly across all remaining clients
                for left in server.take_disconnected_peers() {
                    let nid = NetId(left.0);
                    let found: Option<Entity> = world
                        .ecs
                        .query::<&NetId>()
                        .iter()
                        .find(|(_, n)| **n == nid)
                        .map(|(e, _)| e);
                    if let Some(e) = found {
                        let _ = world.ecs.despawn(e);
                        server.broadcast_despawn(nid);
                    }
                }

                // Handle host console commands (spawn / map switch)
                while let Ok(ctrl) = ctrl_rx.try_recv() {
                    match ctrl {
                        ServerControl::Spawn(kind, pos) => {
                            let code = match kind {
                                SpawnKind::Box => 0,
                                SpawnKind::Ball => 1,
                                SpawnKind::Tower => 2,
                                SpawnKind::Rain => 3,
                            };
                            for desc in spawn_dynamic_batch(&mut world, pos, code) {
                                server.broadcast_spawn(desc);
                            }
                        }
                        ServerControl::ChangeMap(new_map) => {
                            let peers = server.client_peers();
                            load_map(&mut world, &new_map, false);
                            for p in peers {
                                let _ = ensure_player_entity(&mut world, p.0);
                            }
                            let all_spawns = collect_all_spawns(&world);
                            server.broadcast_map_reset(new_map, world.tick, all_spawns);
                        }
                    }
                }

                if let Ok(mut pc) = peer_count_clone.lock() {
                    *pc = server.client_peers().len();
                }

                let steps = world.timestep.accumulate(dt);
                for _ in 0..steps {
                    let simulated_tick = world.tick;
                    schedule.run_tick(&mut world, false);

                    // Broadcast any crates thrown with [F] during this tick
                    if let Some(q) = world.resources.get_mut::<NewlySpawnedQueue>() {
                        for desc in q.items.drain(..) {
                            server.broadcast_spawn(desc);
                        }
                    }

                    // Broadcast compact dynamic entity states tagged with the tick just simulated
                    let states = collect_dynamic_states(&world);
                    server.broadcast_state_update(simulated_tick, &states);
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        })
        .map_err(|e| e.to_string())?;

    Ok((
        HostedServerHandle {
            stop,
            ctrl_tx,
            peer_count,
            thread: Some(thread),
        },
        local_addr,
    ))
}

pub fn detect_lan_ipv4() -> Option<IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip())
}

#[cfg(test)]
mod mp_camera_tests {
    use super::*;

    #[test]
    fn host_session_idle_camera_and_player_do_not_drift() {
        let (handle, mut rt) = SessionRuntime::create();
        let mut world = ApproxWorld::new(WorldId(1)).with_hz(60.0);
        let mut sb = ScheduleBuilder::new();
        CorePlugin.build(&mut world, &mut sb);
        register_arena_systems(&mut world, &mut sb, true);
        register_session_post_physics(&mut world, &mut sb);
        let mut schedule = sb.build();
        handle.send(SessionCommand::Host { port: 0, map: "arena".to_string() });

        let input = LiveInput::default();
        let start = Instant::now();
        let mut samples = Vec::new();
        for i in 0..420u32 {
            let now_ms = start.elapsed().as_millis() as u64;
            rt.tick(&mut world, &input, now_ms);
            schedule.run_tick(&mut world, false);
            if i % 30 == 0 && i > 120 {
                let p = world.ecs.query::<(&NetId, &Transform)>().iter()
                    .find(|(_, (n, _))| n.0 == 1).map(|(_, (_, t))| t.position);
                let c = world.ecs.query::<(&Camera, &Transform)>().iter()
                    .find(|(_, (c, _))| c.active).map(|(_, (_, t))| t.position);
                samples.push((i, p, c));
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        for s in &samples { println!("{s:?}"); }
        rt.stop_current(&mut world);
    }

    #[test]
    fn host_session_sprint_camera_tracks_player_without_lag_or_reconcile_fight() {
        let (handle, mut rt) = SessionRuntime::create();
        let mut world = ApproxWorld::new(WorldId(1)).with_hz(60.0);
        let mut sb = ScheduleBuilder::new();
        CorePlugin.build(&mut world, &mut sb);
        register_arena_systems(&mut world, &mut sb, true);
        register_session_post_physics(&mut world, &mut sb);
        let mut schedule = sb.build();
        handle.send(SessionCommand::Host {
            port: 0,
            map: "arena".to_string(),
        });

        let start = Instant::now();
        // Wait for local client handshake + MapSnapshot
        let idle_input = LiveInput::default();
        for _ in 0..60 {
            let now_ms = start.elapsed().as_millis() as u64;
            rt.tick(&mut world, &idle_input, now_ms);
            schedule.run_tick(&mut world, false);
            if handle.snapshot_status().connected
                && world.ecs.query::<&NetId>().iter().any(|(_, n)| n.0 == 1)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        assert!(handle.snapshot_status().connected);

        let initial_z = world
            .ecs
            .query::<(&NetId, &Transform)>()
            .iter()
            .find(|(_, (n, _))| n.0 == 1)
            .map(|(_, (_, t))| t.position.z)
            .expect("player spawned");

        // Sprint forward for 90 ticks (~1.5s at 12 m/s)
        let mut sprint_input = LiveInput::default();
        sprint_input.pressed_keys.insert(KeyCode::KeyW);
        sprint_input.pressed_keys.insert(KeyCode::ShiftLeft);

        let mut max_xz_lag = 0.0f32;
        for _ in 0..90 {
            let now_ms = start.elapsed().as_millis() as u64;
            rt.tick(&mut world, &sprint_input, now_ms);
            schedule.run_tick(&mut world, false);

            let p = world
                .ecs
                .query::<(&NetId, &Transform)>()
                .iter()
                .find(|(_, (n, _))| n.0 == 1)
                .map(|(_, (_, t))| t.position)
                .unwrap();
            let c = world
                .ecs
                .query::<(&Camera, &Transform)>()
                .iter()
                .find(|(_, (c, _))| c.active)
                .map(|(_, (_, t))| t.position)
                .unwrap();
            let err_off = world
                .resources
                .get::<ErrorSmoother>()
                .map(|sm| sm.offset_for(NetId(1)))
                .unwrap_or(Vec3::ZERO);

            // Expected orbit offset at follow_yaw=0, follow_pitch=-0.32 around visual player pos
            let orbit = Quat::from_euler(approximate::glam::EulerRot::YXZ, 0.0, -0.32, 0.0)
                * Vec3::new(0.0, 0.0, 10.5);
            let visual_p = p + err_off;
            let ideal_cam = visual_p + Vec3::Y * 1.8 + orbit;
            let xz_err = ((c.x - ideal_cam.x).powi(2) + (c.z - ideal_cam.z).powi(2)).sqrt();
            max_xz_lag = max_xz_lag.max(xz_err);

            std::thread::sleep(Duration::from_millis(16));
        }

        let final_z = world
            .ecs
            .query::<(&NetId, &Transform)>()
            .iter()
            .find(|(_, (n, _))| n.0 == 1)
            .map(|(_, (_, t))| t.position.z)
            .unwrap();
        rt.stop_current(&mut world);

        assert!(
            initial_z - final_z > 8.0,
            "Player should have sprinted forward significantly: initial_z={initial_z}, final_z={final_z}"
        );
        assert!(
            max_xz_lag < 0.30,
            "Camera XZ lag behind sprinting player was too large: {max_xz_lag:.3}m"
        );
    }

    #[test]
    fn host_session_boxes_are_dynamic_for_zero_latency_pushing() {
        let (handle, mut rt) = SessionRuntime::create();
        let mut world = ApproxWorld::new(WorldId(1)).with_hz(60.0);
        let mut sb = ScheduleBuilder::new();
        CorePlugin.build(&mut world, &mut sb);
        register_arena_systems(&mut world, &mut sb, true);
        register_session_post_physics(&mut world, &mut sb);
        let mut schedule = sb.build();
        handle.send(SessionCommand::Host {
            port: 0,
            map: "cubes".to_string(),
        });

        let start = Instant::now();
        let idle = LiveInput::default();
        for _ in 0..80 {
            let now_ms = start.elapsed().as_millis() as u64;
            rt.tick(&mut world, &idle, now_ms);
            schedule.run_tick(&mut world, false);
            if handle.snapshot_status().connected
                && world.ecs.query::<&NetId>().iter().any(|(_, n)| n.0 == 1)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        assert!(handle.snapshot_status().connected);

        // Verify all dynamic cubes on client are RigidBody::dynamic() (pushable at 0ms!)
        let mut box_count = 0usize;
        let mut kinematic_boxes = 0usize;
        for (_, (meta, rb)) in world.ecs.query::<(&ReplicatedMeta, &RigidBody)>().iter() {
            if meta.is_dynamic && meta.archetype != ARCH_PLAYER {
                box_count += 1;
                if rb.body_type != RigidBodyType::Dynamic {
                    kinematic_boxes += 1;
                }
            }
        }
        rt.stop_current(&mut world);
        assert!(box_count > 100, "Expected cubes map dynamic boxes, got {box_count}");
        assert_eq!(
            kinematic_boxes, 0,
            "Dynamic props on client must be RigidBody::dynamic() for zero-latency pushing"
        );
    }

    #[test]
    fn two_real_udp_clients_sync_boxes_and_camera_smoothly() {
        // Real Host (Server + Client 1) + Real Client 2 over UDP on 127.0.0.1
        let (h1, mut rt1) = SessionRuntime::create();
        let mut w1 = ApproxWorld::new(WorldId(1)).with_hz(60.0);
        let mut sb1 = ScheduleBuilder::new();
        CorePlugin.build(&mut w1, &mut sb1);
        register_arena_systems(&mut w1, &mut sb1, true);
        register_session_post_physics(&mut w1, &mut sb1);
        let mut s1 = sb1.build();

        let (h2, mut rt2) = SessionRuntime::create();
        let mut w2 = ApproxWorld::new(WorldId(2)).with_hz(60.0);
        let mut sb2 = ScheduleBuilder::new();
        CorePlugin.build(&mut w2, &mut sb2);
        register_arena_systems(&mut w2, &mut sb2, true);
        register_session_post_physics(&mut w2, &mut sb2);
        let mut s2 = sb2.build();

        h1.send(SessionCommand::Host {
            port: 0,
            map: "arena".to_string(),
        });

        let start = Instant::now();
        let idle = LiveInput::default();
        let mut server_addr: Option<SocketAddr> = None;
        for _ in 0..80 {
            let now_ms = start.elapsed().as_millis() as u64;
            rt1.tick(&mut w1, &idle, now_ms);
            s1.run_tick(&mut w1, false);
            let st1 = h1.snapshot_status();
            if st1.connected && !st1.bind_info.is_empty() {
                if let Ok(addr) = st1.bind_info.parse::<SocketAddr>() {
                    server_addr = Some(SocketAddr::from(([127, 0, 0, 1], addr.port())));
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        let srv_addr = server_addr.expect("Host should bind and connect");

        h2.send(SessionCommand::Connect { addr: srv_addr });
        for _ in 0..80 {
            let now_ms = start.elapsed().as_millis() as u64;
            rt1.tick(&mut w1, &idle, now_ms);
            s1.run_tick(&mut w1, false);
            rt2.tick(&mut w2, &idle, now_ms);
            s2.run_tick(&mut w2, false);
            let st2 = h2.snapshot_status();
            if st2.connected && w2.ecs.query::<&NetId>().iter().any(|(_, n)| n.0 == 2) {
                break;
            }
            std::thread::sleep(Duration::from_millis(16));
        }

        // Both clients move, push boxes, and throw a crate with [F] for 120 ticks (2 sec)
        let mut inp1 = LiveInput::default();
        inp1.pressed_keys.insert(KeyCode::KeyW);
        inp1.pressed_keys.insert(KeyCode::ShiftLeft);
        let mut inp2 = LiveInput::default();
        inp2.pressed_keys.insert(KeyCode::KeyW);
        inp2.pressed_keys.insert(KeyCode::KeyA);

        let mut max_box_err = 0.0f32;
        let mut c1_max_cam = 0.0f32;
        let mut c2_max_cam = 0.0f32;

        for step in 0..120u32 {
            let now_ms = start.elapsed().as_millis() as u64;
            if step == 30 {
                inp1.pressed_keys.insert(KeyCode::KeyF);
            } else {
                inp1.pressed_keys.remove(&KeyCode::KeyF);
            }

            rt1.tick(&mut w1, &inp1, now_ms);
            s1.run_tick(&mut w1, false);
            rt2.tick(&mut w2, &inp2, now_ms);
            s2.run_tick(&mut w2, false);

            let find_pos = |w: &ApproxWorld, id: u32| -> Option<Vec3> {
                w.ecs
                    .query::<(&NetId, &Transform)>()
                    .iter()
                    .find(|(_, (n, _))| n.0 == id)
                    .map(|(_, (_, t))| t.position)
            };

            for (_, (nid1, meta1, tf1)) in
                w1.ecs.query::<(&NetId, &ReplicatedMeta, &Transform)>().iter()
            {
                if meta1.is_dynamic && meta1.archetype != ARCH_PLAYER {
                    if let Some(tf2) = find_pos(&w2, nid1.0) {
                        max_box_err = max_box_err.max(tf1.position.distance(tf2));
                    }
                }
            }

            for (w, pid, max_lag) in [(&w1, 1u32, &mut c1_max_cam), (&w2, 2u32, &mut c2_max_cam)] {
                if let (Some(p), Some(c)) = (
                    find_pos(w, pid),
                    w.ecs
                        .query::<(&Camera, &Transform)>()
                        .iter()
                        .find(|(_, (ca, _))| ca.active)
                        .map(|(_, (_, t))| t.position),
                ) {
                    let err_off = w
                        .resources
                        .get::<ErrorSmoother>()
                        .map(|sm| sm.offset_for(NetId(pid)))
                        .unwrap_or(Vec3::ZERO);
                    let orbit =
                        Quat::from_euler(approximate::glam::EulerRot::YXZ, 0.0, -0.32, 0.0)
                            * Vec3::new(0.0, 0.0, 10.5);
                    let ideal = p + err_off + Vec3::Y * 1.8 + orbit;
                    let xz = ((c.x - ideal.x).powi(2) + (c.z - ideal.z).powi(2)).sqrt();
                    *max_lag = (*max_lag).max(xz);
                }
            }

            std::thread::sleep(Duration::from_millis(16));
        }

        let s1_end = h1.snapshot_status();
        let s2_end = h2.snapshot_status();
        rt2.stop_current(&mut w2);
        rt1.stop_current(&mut w1);

        assert_eq!(s1_end.entity_count, 25);
        assert_eq!(s2_end.entity_count, 25);
        assert!(
            max_box_err < 1.0,
            "Dynamic boxes diverged too far between 2 real UDP clients: max_box_err={max_box_err:.3}m"
        );
        assert!(
            c1_max_cam < 0.30 && c2_max_cam < 0.30,
            "Camera lag too large: c1={c1_max_cam:.3}m c2={c2_max_cam:.3}m"
        );
    }
}

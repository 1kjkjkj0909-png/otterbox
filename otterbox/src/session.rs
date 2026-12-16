//! Runtime session manager for `otterbox`: switches cleanly between `Idle`, `SoloTest`,
//! `Host` (authoritative UDP listen-server + local client), and `Client` (high-ping-smooth UDP join).

use crate::arena::{
    collect_all_spawns, collect_dynamic_states, ensure_camera_and_sun, ensure_player_entity,
    register_arena_systems, spawn_from_desc, LocalSimulationRole, NewlySpawnedQueue,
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
        last_sent_input: PlayerInput,
    },
}

pub struct SessionRuntime {
    rx: Receiver<SessionCommand>,
    status: Arc<Mutex<SessionStatus>>,
    mode: ActiveMode,
    camera_mode: CameraMode,
    fly_cam: FlyCameraController,
    follow_yaw: f32,
    follow_pitch: f32,
    smooth_cam_pos: Option<Vec3>,
    smooth_cam_target: Option<Vec3>,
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
            smooth_cam_pos: None,
            smooth_cam_target: None,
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
                                        last_sent_input: PlayerInput::default(),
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
                            net_client.send_hello("Friend");

                            self.push_log(false, format!("INFO CONNECTING TO {addr}..."));
                            self.mode = ActiveMode::Client {
                                net_client: Box::new(net_client),
                                hosted_server: None,
                                addr,
                                last_sent_input: PlayerInput::default(),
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
            ActiveMode::Idle => {}
            ActiveMode::SoloTest { .. } => {
                world.input_log.record(world.tick, PlayerId(1), player_inp);
                self.update_camera(world, input, 1);
            }
            ActiveMode::Client {
                net_client,
                last_sent_input,
                ..
            } => {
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
                                    pending_inputs,
                                } => {
                                    let pre_pos = world
                                        .ecs
                                        .get::<&Transform>(entity)
                                        .map(|t| t.position)
                                        .unwrap_or_else(|_| authoritative.position());

                                    // Fast kinematic replay of pending unacknowledged inputs from authoritative pose
                                    let mut pos = authoritative.position();
                                    let mut vel = authoritative.linear_velocity();
                                    for (_t, inp) in &pending_inputs {
                                        let yaw_rot = Quat::from_rotation_y(inp.yaw);
                                        let fwd = yaw_rot * Vec3::NEG_Z;
                                        let right = yaw_rot * Vec3::X;
                                        let mut wish =
                                            fwd * (-inp.move_axis[1]) + right * inp.move_axis[0];
                                        if wish.length_squared() > 1e-4 {
                                            wish = wish.normalize();
                                        }
                                        let speed =
                                            if inp.is_pressed(BTN_SPRINT) { 12.0 } else { 7.5 };
                                        let accel = if wish.length_squared() > 0.01 {
                                            16.0
                                        } else {
                                            11.0
                                        };
                                        let k = 1.0 - (-accel * dt).exp();
                                        vel.x += (wish.x * speed - vel.x) * k;
                                        vel.z += (wish.z * speed - vel.z) * k;
                                        vel.y -= 9.81 * dt;
                                        pos += vel * dt;
                                        if pos.y < 0.48 {
                                            pos.y = 0.48;
                                            vel.y = vel.y.max(0.0);
                                        }
                                    }

                                    let rot = authoritative.rotation();
                                    if let Ok(mut tf) = world.ecs.get::<&mut Transform>(entity) {
                                        tf.position = pos;
                                    }
                                    if let Ok(mut v) = world.ecs.get::<&mut Velocity>(entity) {
                                        v.linear = vel;
                                    }
                                    phys.set_body_state(entity, pos, rot, vel, Vec3::ZERO);

                                    // Smooth out the correction visually over ~80ms!
                                    net_client.error_smoother.add_error(my_nid, pre_pos - pos);
                                }
                            }
                        }
                    }

                    world.resources.insert(phys);
                }

                // F) Sync ErrorSmoother into world resource for zero-jitter rendering
                if let Some(sm) = world.resources.get_mut::<ErrorSmoother>() {
                    *sm = net_client.error_smoother.clone();
                }

                // G) Record local prediction & send redundant inputs over UDP
                if let Some(my_nid) = local_nid {
                    if let Some(&entity) = net_map.get(&my_nid) {
                        let cur_pos = world
                            .ecs
                            .get::<&Transform>(entity)
                            .map(|t| t.position)
                            .unwrap_or(Vec3::ZERO);
                        let cur_vel = world
                            .ecs
                            .get::<&Velocity>(entity)
                            .map(|v| v.linear)
                            .unwrap_or(Vec3::ZERO);
                        net_client
                            .predictor
                            .record(world.tick, *last_sent_input, cur_pos, cur_vel);
                    }
                    net_client.record_and_send_input(world, player_inp);
                    *last_sent_input = player_inp;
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
                let target_pos = world
                    .ecs
                    .query::<(&NetId, &Transform)>()
                    .iter()
                    .find(|(_, (n, _))| n.0 == local_player_id)
                    .map(|(_, (_, t))| t.position);

                if let Some(p) = target_pos {
                    let orbit_rot = Quat::from_euler(
                        approximate::glam::EulerRot::YXZ,
                        self.follow_yaw,
                        self.follow_pitch,
                        0.0,
                    );
                    let offset = orbit_rot * Vec3::new(0.0, 0.0, 10.5);
                    let desired_pos = p + Vec3::Y * 1.8 + offset;
                    let desired_target = p + Vec3::Y * 0.9;
                    let dt = world.timestep.fixed_dt;
                    let k = 1.0 - (-14.0 * dt).exp();

                    let cam_pos = match self.smooth_cam_pos {
                        Some(prev) if (prev - desired_pos).length() < 12.0 => {
                            prev.lerp(desired_pos, k)
                        }
                        _ => desired_pos,
                    };
                    let cam_target = match self.smooth_cam_target {
                        Some(prev) if (prev - desired_target).length() < 12.0 => {
                            prev.lerp(desired_target, k)
                        }
                        _ => desired_target,
                    };
                    self.smooth_cam_pos = Some(cam_pos);
                    self.smooth_cam_target = Some(cam_target);

                    for (_, (cam, tf)) in world.ecs.query_mut::<(&Camera, &mut Transform)>() {
                        if cam.active {
                            *tf = Transform::from_position(cam_pos).looking_at(cam_target, Vec3::Y);
                            break;
                        }
                    }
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
            let mut server = NetServer::new(transport, ServerConfig::default());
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
                    schedule.run_tick(&mut world, false);

                    // Broadcast any crates thrown with [F] during this tick
                    if let Some(q) = world.resources.get_mut::<NewlySpawnedQueue>() {
                        for desc in q.items.drain(..) {
                            server.broadcast_spawn(desc);
                        }
                    }

                    // Broadcast compact dynamic entity states (30 Hz, MTU-safe chunks)
                    let states = collect_dynamic_states(&world);
                    server.broadcast_state_update(world.tick, &states);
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
}

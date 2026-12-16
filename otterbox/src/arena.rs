//! Shared deterministic Otterbox archetypes, asset handles, and gameplay systems.

use approximate::core::{BTN_FIRE, BTN_JUMP, BTN_SPRINT};
use approximate::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

// Deterministic Mesh handle indices (matching `upload_arena_assets`)
pub const MESH_UNIT_CUBE: Handle<MeshAsset> = Handle::new(0, 1);
pub const MESH_UNIT_BALL: Handle<MeshAsset> = Handle::new(1, 1);
pub const MESH_GLB_0: Handle<MeshAsset> = Handle::new(2, 1);
pub const MESH_GLB_1: Handle<MeshAsset> = Handle::new(3, 1);
pub const MESH_GLB_2: Handle<MeshAsset> = Handle::new(4, 1);

// Deterministic Material handle indices
pub const MAT_FLOOR: Handle<MaterialAsset> = Handle::new(0, 1);
pub const MAT_STATIC_ACCENT: Handle<MaterialAsset> = Handle::new(1, 1);
pub const MAT_WHITE: Handle<MaterialAsset> = Handle::new(2, 1);
pub const MAT_CRATE_A: Handle<MaterialAsset> = Handle::new(3, 1);
pub const MAT_CRATE_B: Handle<MaterialAsset> = Handle::new(4, 1);
pub const MAT_BALL_GOLD: Handle<MaterialAsset> = Handle::new(5, 1);
pub const MAT_PIN_RED: Handle<MaterialAsset> = Handle::new(6, 1);
pub const MAT_DOMINO: Handle<MaterialAsset> = Handle::new(7, 1);
pub const MAT_PLAYER_BASE: u32 = 8; // Slots 8..16 for up to 8 players
pub const MAT_CUBE_PALETTE_BASE: u32 = 16; // Slots 16..24: Shallot-style vibrant cube palette
pub const MAT_CUBE_PALETTE_COUNT: u32 = 8;

/// Returns a deterministic vibrant Shallot-style cube material for index `i`.
#[inline]
pub const fn cube_palette_mat(i: u32) -> Handle<MaterialAsset> {
    Handle::new(MAT_CUBE_PALETTE_BASE + (i % MAT_CUBE_PALETTE_COUNT), 1)
}

// Replicated entity archetypes
pub const ARCH_PLAYER: u16 = 1;
pub const ARCH_BOX: u16 = 2;
pub const ARCH_BALL: u16 = 3;
pub const ARCH_STATIC_BOX: u16 = 10;
pub const ARCH_PROP_SPIN: u16 = 11;

/// Metadata attached to every replicated entity on the server so `MapSnapshot` & `EntitySpawn`
/// can replicate exact geometry & physics shapes to clients in compact bytes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ReplicatedMeta {
    pub archetype: u16,
    pub owner: PeerId,
    pub half_extents: [f32; 3],
    pub is_dynamic: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SpinProp(pub f32);

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct SpawnCooldown(pub u32);

/// Controls whether `otterbox::player_actions` spawns crates locally (`Solo`) or lets
/// the authoritative server spawn and replicate them (`Client`/`Host`).
#[derive(Debug, Default)]
pub struct LocalSimulationRole {
    pub is_network_client: bool,
}

/// Queue of newly spawned `NetSpawnDesc`s emitted during a server tick so `NetServer` broadcasts them.
#[derive(Default)]
pub struct NewlySpawnedQueue {
    pub items: Vec<NetSpawnDesc>,
}

fn resolve_asset_path(filename: &str) -> Option<PathBuf> {
    let direct = Path::new(filename);
    if direct.exists() {
        return Some(direct.to_path_buf());
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let near_exe = dir.join(filename);
            if near_exe.exists() {
                return Some(near_exe);
            }
        }
    }
    // Игра живёт в `otterbox/` рядом с `engine/`, поэтому ассеты ищем
    // в папке игры и в корне репозитория.
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for dir in [manifest_dir, manifest_dir.parent().unwrap_or(manifest_dir)] {
        let p = dir.join(filename);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// Uploads unit cube (half-extents 1.0), unit sphere (radius 1.0), and workspace `.glb` models.
/// Because unit meshes are scaled via `Transform.scale`, ANY platform, ramp, domino, pin,
/// or crate size works with zero extra GPU mesh uploads!
pub fn upload_arena_assets(device: &approximate::app::wgpu::Device, renderer: &mut ApproxRenderer) {
    // Mesh 0: Unit cube (half-extents 1.0 -> Transform.scale == half_extents!)
    let _ = renderer
        .assets
        .upload_mesh(device, &CpuMesh::cuboid(1.0, 1.0, 1.0));
    // Mesh 1: Unit sphere (radius 1.0 -> Transform.scale == Vec3::splat(radius)!)
    let _ = renderer
        .assets
        .upload_mesh(device, &CpuMesh::sphere(1.0, 14, 20));

    // Meshes 2..=4: workspace `.glb` showcase props
    let fallback = CpuMesh::cuboid(0.7, 0.7, 0.7);
    for (file, extent) in [
        ("machine_gun.glb", 2.6),
        ("steam_turbine.glb", 2.8),
        ("sniper_rifle.glb", 2.8),
    ] {
        let mesh = match resolve_asset_path(file) {
            Some(p) => load_gltf_merged(&p, Some(extent)).unwrap_or_else(|_| fallback.clone()),
            None => fallback.clone(),
        };
        let _ = renderer.assets.upload_mesh(device, &mesh);
    }

    // Materials 0..=7
    let _ = renderer
        .assets
        .add_material(MaterialData::color(0.18, 0.20, 0.24)); // 0: floor
    let _ = renderer
        .assets
        .add_material(MaterialData::color(0.30, 0.34, 0.40)); // 1: static platforms / ramps
    let _ = renderer
        .assets
        .add_material(MaterialData::color(1.00, 1.00, 1.00)); // 2: white (glTF vertex colors)
    let _ = renderer
        .assets
        .add_material(MaterialData::color(0.96, 0.56, 0.16)); // 3: amber crate
    let _ = renderer
        .assets
        .add_material(MaterialData::color(0.88, 0.32, 0.24)); // 4: rust crate
    let _ = renderer
        .assets
        .add_material(MaterialData::color(0.96, 0.80, 0.26)); // 5: gold ball
    let _ = renderer
        .assets
        .add_material(MaterialData::color(0.94, 0.26, 0.26)); // 6: bowling pin red
    let _ = renderer
        .assets
        .add_material(MaterialData::color(0.86, 0.76, 0.58)); // 7: ivory domino

    // Materials 8..=15: 8 distinct player colors
    let player_colors = [
        (1.00, 0.64, 0.15), // P1: Amber
        (0.26, 0.76, 0.96), // P2: Cyan
        (0.32, 0.88, 0.48), // P3: Green
        (0.96, 0.36, 0.54), // P4: Magenta
        (0.84, 0.52, 0.98), // P5: Violet
        (0.98, 0.88, 0.30), // P6: Yellow
        (0.96, 0.46, 0.26), // P7: Coral
        (0.86, 0.90, 0.94), // P8: Silver
    ];
    for (r, g, b) in player_colors {
        let _ = renderer
            .assets
            .add_material(MaterialData::color(r, g, b));
    }

    // Materials 16..=23: Shallot-style vibrant modern pastel/indie cube palette
    let cube_colors = [
        (0.95, 0.42, 0.36), // Coral Red
        (0.98, 0.70, 0.24), // Warm Amber
        (0.96, 0.88, 0.42), // Sun Yellow
        (0.34, 0.82, 0.62), // Mint Teal
        (0.32, 0.66, 0.96), // Sky Blue
        (0.68, 0.50, 0.94), // Soft Lavender
        (0.95, 0.52, 0.72), // Rose Pink
        (0.90, 0.88, 0.82), // Warm Ivory
    ];
    for (r, g, b) in cube_colors {
        let _ = renderer
            .assets
            .add_material(MaterialData::color(r, g, b));
    }
}

/// Registers Otterbox physics & gameplay systems.
///
/// When `local_only_player` is `Some(pid)`, the client only predicts movement for `pid`
/// (remote players & physics objects are smoothly driven by `SnapshotInterpolator`).
/// On Solo / Authoritative Server (`None`), all players (`1..=8`) are simulated authoritatively.
pub fn register_arena_systems(
    world: &mut ApproxWorld,
    schedule: &mut ScheduleBuilder,
    is_network_client: bool,
) {
    world
        .registry
        .register_component::<NetId>(approximate::core::TYPE_NET_ID);
    world.resources.insert(NewlySpawnedQueue::default());
    world
        .resources
        .insert(LocalSimulationRole { is_network_client });
    PhysicsPlugin::default().build(world, schedule);

    // Parallel system: rotate showcase props
    schedule.add_fn(
        Stage::Gameplay,
        "otterbox::spin_props",
        Access::new()
            .read_component::<SpinProp>()
            .write_component::<Transform>(),
        |ctx| {
            let dt = ctx.fixed_dt();
            for (_, (spin, tf)) in ctx.query::<(&SpinProp, &mut Transform)>().iter() {
                tf.rotation = Quat::from_rotation_y(spin.0 * dt) * tf.rotation;
            }
        },
    );

    // Exclusive gameplay system: player movement, jump, and F-key throwable crates
    schedule.add_exclusive_fn(Stage::Gameplay, "otterbox::player_actions", |world| {
        let is_net_client = world
            .resources
            .get::<LocalSimulationRole>()
            .map(|r| r.is_network_client)
            .unwrap_or(false);
        let tick = world.tick;
        let mut to_spawn: Vec<(Vec3, Vec3)> = Vec::new();

        let mut players: Vec<(u32, Entity)> = world
            .ecs
            .query::<(&NetId, &RigidBody)>()
            .iter()
            .filter(|(_, (nid, rb))| {
                nid.0 >= 1 && nid.0 <= 8 && rb.body_type == RigidBodyType::Dynamic
            })
            .map(|(e, (nid, _))| (nid.0, e))
            .collect();
        players.sort_by_key(|&(id, _)| id);

        for (pid, entity) in players {
            let inp = world.input_log.get_or_latest(tick, PlayerId(pid));
            let yaw_rot = Quat::from_rotation_y(inp.yaw);
            let fwd = yaw_rot * Vec3::NEG_Z;
            let right = yaw_rot * Vec3::X;
            let mut wish = fwd * (-inp.move_axis[1]) + right * inp.move_axis[0];
            if wish.length_squared() > 1e-4 {
                wish = wish.normalize();
            }

            if let Ok(mut vel) = world.ecs.get::<&mut Velocity>(entity) {
                let speed = if inp.is_pressed(BTN_SPRINT) {
                    12.0
                } else {
                    7.5
                };
                let dt = world.timestep.fixed_dt;
                let accel = if wish.length_squared() > 0.01 {
                    16.0
                } else {
                    11.0
                };
                let k = 1.0 - (-accel * dt).exp();
                vel.linear.x += (wish.x * speed - vel.linear.x) * k;
                vel.linear.z += (wish.z * speed - vel.linear.z) * k;

                // Grounded check via short downward raycast (works on ramps & parkour platforms!)
                let grounded = if let (Ok(tf), Some(phys)) = (
                    world.ecs.get::<&Transform>(entity),
                    world.resources.get::<PhysicsWorld>(),
                ) {
                    phys.raycast(tf.position + Vec3::NEG_Y * 0.49, Vec3::NEG_Y, 0.22, true)
                        .is_some()
                        || tf.position.y <= 0.65
                } else {
                    false
                };

                if inp.is_pressed(BTN_JUMP) && grounded && vel.linear.y.abs() < 0.8 {
                    vel.linear.y = 7.8;
                }
            }

            // Only authoritative server or solo world spawns replicated crates on `F`
            if !is_net_client {
                if let Ok(mut cd) = world.ecs.get::<&mut SpawnCooldown>(entity) {
                    if cd.0 > 0 {
                        cd.0 -= 1;
                    } else if inp.is_pressed(BTN_FIRE) {
                        if let Ok(tf) = world.ecs.get::<&Transform>(entity) {
                            let launch_dir = (fwd + Vec3::Y * 0.35).normalize();
                            to_spawn
                                .push((tf.position + fwd * 1.15 + Vec3::Y * 0.45, launch_dir * 10.5));
                            cd.0 = 18;
                        }
                    }
                }
            }
        }

        if !to_spawn.is_empty() {
            let start_id = next_free_net_id(world);
            for (nid, (pos, vel)) in (start_id..).zip(to_spawn) {
                let mat = if nid % 2 == 0 {
                    MAT_CRATE_A
                } else {
                    MAT_CRATE_B
                };
                let desc = NetSpawnDesc {
                    net_id: NetId(nid),
                    owner: PeerId::SERVER,
                    archetype: ARCH_BOX,
                    mesh: MESH_UNIT_CUBE,
                    material: mat,
                    half_extents: [0.45, 0.45, 0.45],
                    pos: pos.to_array(),
                    rot: QuantizedQuat::from_quat(Quat::IDENTITY),
                    linvel: vel.to_array(),
                    is_dynamic: true,
                };
                spawn_from_desc(world, &desc, None);
                if let Some(q) = world.resources.get_mut::<NewlySpawnedQueue>() {
                    q.items.push(desc);
                }
            }
        }
    });
}

pub fn next_free_net_id(world: &ApproxWorld) -> u32 {
    world
        .ecs
        .query::<&NetId>()
        .iter()
        .map(|(_, n)| n.0)
        .max()
        .unwrap_or(100)
        .max(100)
        + 1
}

/// Spawns any replicated entity from a `NetSpawnDesc`.
///
/// - On Server / Solo (`local_client_peer == None`): dynamic objects are full `RigidBody::dynamic()`.
/// - On Network Client (`local_client_peer == Some(my_pid)`): ONLY the local player (`net_id == my_pid`)
///   is `RigidBody::dynamic()` for 0ms prediction; all other dynamic entities are
///   `RigidBody::kinematic_position_based()` driven smoothly by `SnapshotInterpolator` so
///   they collide with the local player and glide at silky 144 FPS with ZERO physics fighting!
pub fn spawn_from_desc(
    world: &mut ApproxWorld,
    desc: &NetSpawnDesc,
    local_client_peer: Option<PeerId>,
) -> Entity {
    // Avoid duplicates if already spawned
    if let Some((existing, _)) = world
        .ecs
        .query::<&NetId>()
        .iter()
        .find(|(_, n)| n.0 == desc.net_id.0)
    {
        return existing;
    }

    let pos = Vec3::from_array(desc.pos);
    let rot = desc.rot.to_quat();
    let he = Vec3::from_array(desc.half_extents);
    let vel = Vec3::from_array(desc.linvel);

    let scale = if desc.archetype == ARCH_PROP_SPIN {
        Vec3::ONE
    } else if desc.archetype == ARCH_BALL || desc.archetype == ARCH_PLAYER {
        Vec3::splat(he.x)
    } else {
        he
    };

    let tf = Transform {
        position: pos,
        rotation: rot,
        scale,
    };

    let meta = ReplicatedMeta {
        archetype: desc.archetype,
        owner: desc.owner,
        half_extents: desc.half_extents,
        is_dynamic: desc.is_dynamic,
    };

    let is_remote_dynamic = match local_client_peer {
        Some(my_peer) => desc.is_dynamic && desc.net_id != NetId(my_peer.0),
        None => false,
    };

    match desc.archetype {
        ARCH_PROP_SPIN => world.ecs.spawn((
            desc.net_id,
            meta,
            tf,
            SpinProp(if desc.net_id.0.is_multiple_of(2) { 0.45 } else { -0.45 }),
            MeshHandle(desc.mesh),
            MaterialHandle(desc.material),
        )),
        ARCH_STATIC_BOX => world.ecs.spawn((
            desc.net_id,
            meta,
            tf,
            RigidBody::fixed(),
            Collider::cuboid(he.x, he.y, he.z),
            MeshHandle(desc.mesh),
            MaterialHandle(desc.material),
        )),
        ARCH_PLAYER => {
            let rb = if is_remote_dynamic {
                RigidBody::kinematic_position_based()
            } else {
                RigidBody::dynamic().with_locked_rotations()
            };
            world.ecs.spawn((
                desc.net_id,
                meta,
                tf,
                rb,
                Collider::ball(he.x).with_restitution(0.15),
                Velocity::linear(vel),
                SpawnCooldown::default(),
                MeshHandle(desc.mesh),
                MaterialHandle(desc.material),
            ))
        }
        ARCH_BALL => {
            let rb = if is_remote_dynamic {
                RigidBody::kinematic_position_based()
            } else {
                RigidBody::dynamic()
            };
            world.ecs.spawn((
                desc.net_id,
                meta,
                tf,
                rb,
                Collider::ball(he.x).with_restitution(0.5),
                Velocity::linear(vel),
                MeshHandle(desc.mesh),
                MaterialHandle(desc.material),
            ))
        }
        _ => {
            // ARCH_BOX (crates, bowling pins, dominoes)
            let rb = if is_remote_dynamic {
                RigidBody::kinematic_position_based()
            } else {
                RigidBody::dynamic()
            };
            world.ecs.spawn((
                desc.net_id,
                meta,
                tf,
                rb,
                Collider::cuboid(he.x, he.y, he.z),
                Velocity::linear(vel),
                MeshHandle(desc.mesh),
                MaterialHandle(desc.material),
            ))
        }
    }
}

/// Ensures player avatar `player_id` (`1..=8`) exists on the server/solo world and returns its `NetSpawnDesc`.
pub fn ensure_player_entity(world: &mut ApproxWorld, player_id: u32) -> Option<NetSpawnDesc> {
    if world
        .ecs
        .query::<&NetId>()
        .iter()
        .any(|(_, n)| n.0 == player_id)
    {
        return None;
    }

    let slot = player_id.saturating_sub(1) % 8;
    let angle = (slot as f32 / 8.0) * std::f32::consts::TAU;
    let spawn_pos = Vec3::new(angle.cos() * 3.5, 1.0, 5.5 + angle.sin() * 1.8);
    let mat = Handle::<MaterialAsset>::new(MAT_PLAYER_BASE + slot, 1);

    let desc = NetSpawnDesc {
        net_id: NetId(player_id),
        owner: PeerId(player_id),
        archetype: ARCH_PLAYER,
        mesh: MESH_UNIT_BALL,
        material: mat,
        half_extents: [0.48, 0.48, 0.48],
        pos: spawn_pos.to_array(),
        rot: QuantizedQuat::from_quat(Quat::IDENTITY),
        linvel: [0.0; 3],
        is_dynamic: true,
    };
    spawn_from_desc(world, &desc, None);
    Some(desc)
}

/// Collects all replicated entity spawn descriptors from the authoritative server world.
pub fn collect_all_spawns(world: &ApproxWorld) -> Vec<NetSpawnDesc> {
    let mut out = Vec::new();
    for (entity, (nid, meta, tf, mesh, mat)) in world
        .ecs
        .query::<(&NetId, &ReplicatedMeta, &Transform, &MeshHandle, &MaterialHandle)>()
        .iter()
    {
        let linvel = world
            .ecs
            .get::<&Velocity>(entity)
            .map(|v| v.linear.to_array())
            .unwrap_or([0.0; 3]);
        out.push(NetSpawnDesc {
            net_id: *nid,
            owner: meta.owner,
            archetype: meta.archetype,
            mesh: mesh.0,
            material: mat.0,
            half_extents: meta.half_extents,
            pos: tf.position.to_array(),
            rot: QuantizedQuat::from_quat(tf.rotation),
            linvel,
            is_dynamic: meta.is_dynamic,
        });
    }
    out.sort_by_key(|d| d.net_id);
    out
}

/// Collects compact `NetEntityState`s for all dynamic entities (for 30 Hz server broadcast).
pub fn collect_dynamic_states(world: &ApproxWorld) -> Vec<NetEntityState> {
    let mut out = Vec::new();
    for (entity, (nid, meta, tf)) in world
        .ecs
        .query::<(&NetId, &ReplicatedMeta, &Transform)>()
        .iter()
    {
        if !meta.is_dynamic {
            continue;
        }
        let (linvel, angvel) = world
            .ecs
            .get::<&Velocity>(entity)
            .map(|v| (v.linear.to_array(), v.angular.to_array()))
            .unwrap_or(([0.0; 3], [0.0; 3]));
        out.push(NetEntityState {
            net_id: *nid,
            pos: tf.position.to_array(),
            rot: QuantizedQuat::from_quat(tf.rotation),
            linvel,
            angvel,
        });
    }
    out.sort_by_key(|s| s.net_id);
    out
}

/// Spawns local camera, sun, and warm/cool scene accent point lights.
pub fn ensure_camera_and_sun(world: &mut ApproxWorld) {
    let has_cam = world.ecs.query::<&Camera>().iter().next().is_some();
    if !has_cam {
        world.ecs.spawn((
            Transform::from_xyz(0.0, 5.5, 11.5).looking_at(Vec3::new(0.0, 1.0, 0.0), Vec3::Y),
            Camera::default(),
        ));
    }
    let has_light = world.ecs.query::<&Light>().iter().next().is_some();
    if !has_light {
        world.ecs.spawn((
            Transform::from_xyz(8.0, 14.0, 7.0).looking_at(Vec3::ZERO, Vec3::Y),
            Light {
                kind: LightKind::Directional,
                color: Vec3::new(1.0, 0.96, 0.88),
                intensity: 1.25,
            },
        ));
        // Subtle warm & cool accent point lights (shine vividly in `sky night` / `sky dusk`!)
        world.ecs.spawn((
            Transform::from_xyz(-5.5, 3.2, -3.5),
            Light {
                kind: LightKind::Point { range: 14.0 },
                color: Vec3::new(1.0, 0.62, 0.24),
                intensity: 1.6,
            },
        ));
        world.ecs.spawn((
            Transform::from_xyz(5.5, 3.2, -3.5),
            Light {
                kind: LightKind::Point { range: 14.0 },
                color: Vec3::new(0.32, 0.72, 1.0),
                intensity: 1.4,
            },
        ));
    }
}

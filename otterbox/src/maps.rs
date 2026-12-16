//! 5 playable physics test maps for `otterbox` (`arena`, `bowling`, `domino`, `parkour`, `chaos`).
//!
//! Every map builds strictly via `NetSpawnDesc` so Solo, Hosted Server, and all Connected Friends
//! receive the exact same geometry, props, and physics bodies.

use crate::arena::{
    cube_palette_mat, ensure_camera_and_sun, ensure_player_entity, next_free_net_id,
    spawn_from_desc, ARCH_BALL, ARCH_BOX, ARCH_PROP_SPIN, ARCH_STATIC_BOX, MAT_BALL_GOLD,
    MAT_CRATE_A, MAT_CRATE_B, MAT_DOMINO, MAT_FLOOR, MAT_PIN_RED, MAT_STATIC_ACCENT, MAT_WHITE,
    MESH_GLB_0, MESH_GLB_1, MESH_GLB_2, MESH_UNIT_BALL, MESH_UNIT_CUBE,
};
use approximate::prelude::*;

pub const ALL_MAPS: &[(&str, &str)] = &[
    ("cubes", "Shallot-style 180-cube physics avalanche + smooth chute"),
    ("wall", "120-cube colorful brick wall + wrecker balls"),
    ("stack", "144-cube mega skyscraper tower (4x4x9)"),
    ("arena", "GLB showcase pedestals + ramps + crate tower"),
    ("bowling", "Physics bowling alley: 15 pins + heavy boulders + launch ramp"),
    ("domino", "32-piece S-curve physics domino chain into a finale tower"),
    ("parkour", "Floating platforms, ramps, stairs & elevated crate pile"),
    ("chaos", "Walled pit with a 38-piece pyramid of crates & bouncy spheres"),
];

pub fn normalize_map_name(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    ALL_MAPS
        .iter()
        .find(|&&(id, _)| id == lower)
        .map(|&(id, _)| id)
}

/// Clears the world and loads the requested physics test map.
pub fn load_map(world: &mut ApproxWorld, map_name: &str, spawn_player_1: bool) {
    world.ecs.clear();
    world.input_log.clear();
    world.snapshots.clear();
    world.tick = TickId(0);
    world.rng = DeterministicRng::new(0x077E_8B0C);
    world
        .resources
        .insert(PhysicsWorld::new(Vec3::new(0.0, -9.81, 0.0)));

    ensure_camera_and_sun(world);

    let mut id_gen = 100u32;
    let add = |world: &mut ApproxWorld, desc: NetSpawnDesc| {
        spawn_from_desc(world, &desc, None);
    };

    // Helper closures for building map geometry cleanly
    let make_static = |id: &mut u32, pos: Vec3, he: Vec3, rot: Quat, mat: Handle<MaterialAsset>| {
        let cur = *id;
        *id += 1;
        NetSpawnDesc {
            net_id: NetId(cur),
            owner: PeerId::SERVER,
            archetype: ARCH_STATIC_BOX,
            mesh: MESH_UNIT_CUBE,
            material: mat,
            half_extents: he.to_array(),
            pos: pos.to_array(),
            rot: QuantizedQuat::from_quat(rot),
            linvel: [0.0; 3],
            is_dynamic: false,
        }
    };

    let make_box = |id: &mut u32, pos: Vec3, he: Vec3, rot: Quat, mat: Handle<MaterialAsset>| {
        let cur = *id;
        *id += 1;
        NetSpawnDesc {
            net_id: NetId(cur),
            owner: PeerId::SERVER,
            archetype: ARCH_BOX,
            mesh: MESH_UNIT_CUBE,
            material: mat,
            half_extents: he.to_array(),
            pos: pos.to_array(),
            rot: QuantizedQuat::from_quat(rot),
            linvel: [0.0; 3],
            is_dynamic: true,
        }
    };

    let make_ball = |id: &mut u32, pos: Vec3, radius: f32, mat: Handle<MaterialAsset>| {
        let cur = *id;
        *id += 1;
        NetSpawnDesc {
            net_id: NetId(cur),
            owner: PeerId::SERVER,
            archetype: ARCH_BALL,
            mesh: MESH_UNIT_BALL,
            material: mat,
            half_extents: [radius, radius, radius],
            pos: pos.to_array(),
            rot: QuantizedQuat::from_quat(Quat::IDENTITY),
            linvel: [0.0; 3],
            is_dynamic: true,
        }
    };

    match map_name {
        "cubes" => {
            // Shallot-style studio floor + angled slide chute + 180 tumbling colorful cubes!
            add(
                world,
                make_static(
                    &mut id_gen,
                    Vec3::new(0.0, -0.25, 0.0),
                    Vec3::new(22.0, 0.25, 22.0),
                    Quat::IDENTITY,
                    MAT_FLOOR,
                ),
            );
            // Gentle funnel chute so cubes pour and scatter dramatically across the floor
            add(
                world,
                make_static(
                    &mut id_gen,
                    Vec3::new(0.0, 3.8, -5.5),
                    Vec3::new(4.2, 0.18, 4.5),
                    Quat::from_rotation_x(0.32),
                    MAT_STATIC_ACCENT,
                ),
            );
            for side in [-4.4, 4.4] {
                add(
                    world,
                    make_static(
                        &mut id_gen,
                        Vec3::new(side, 4.6, -5.5),
                        Vec3::new(0.2, 1.0, 4.5),
                        Quat::from_rotation_x(0.32),
                        MAT_STATIC_ACCENT,
                    ),
                );
            }

            // 180 smooth colorful cubes stacked in a 6x5x6 column ready to cascade!
            let mut idx = 0u32;
            for layer in 0..6 {
                for gx in 0..6 {
                    for gz in 0..5 {
                        let jitter_x = world.rng.range_f32(-0.04, 0.04);
                        let jitter_z = world.rng.range_f32(-0.04, 0.04);
                        let px = (gx as f32 - 2.5) * 0.92 + jitter_x;
                        let pz = -6.2 + (gz as f32 - 2.0) * 0.92 + jitter_z;
                        let py = 6.2 + layer as f32 * 0.94;
                        let rot = Quat::from_euler(
                            approximate::glam::EulerRot::YXZ,
                            world.rng.range_f32(-0.2, 0.2),
                            world.rng.range_f32(-0.15, 0.15),
                            world.rng.range_f32(-0.15, 0.15),
                        );
                        add(
                            world,
                            make_box(
                                &mut id_gen,
                                Vec3::new(px, py, pz),
                                Vec3::splat(0.42),
                                rot,
                                cube_palette_mat(idx),
                            ),
                        );
                        idx += 1;
                    }
                }
            }
        }

        "wall" => {
            // Wide studio floor + 12x10 colorful brick wall (120 cubes) + heavy wrecker balls!
            add(
                world,
                make_static(
                    &mut id_gen,
                    Vec3::new(0.0, -0.25, 0.0),
                    Vec3::new(22.0, 0.25, 22.0),
                    Quat::IDENTITY,
                    MAT_FLOOR,
                ),
            );
            let mut idx = 0u32;
            for row in 0..10 {
                let stagger = if row % 2 == 0 { 0.0 } else { 0.46 };
                for col in 0..12 {
                    let x = (col as f32 - 5.5) * 0.94 + stagger;
                    let y = 0.46 + row as f32 * 0.91;
                    add(
                        world,
                        make_box(
                            &mut id_gen,
                            Vec3::new(x, y, -3.5),
                            Vec3::splat(0.44),
                            Quat::IDENTITY,
                            cube_palette_mat(idx),
                        ),
                    );
                    idx += 1;
                }
            }
            for i in -1..=1 {
                add(
                    world,
                    make_ball(
                        &mut id_gen,
                        Vec3::new(i as f32 * 3.0, 0.85, 2.8),
                        0.80,
                        MAT_BALL_GOLD,
                    ),
                );
            }
        }

        "stack" => {
            // Mega 4x4x9 architectural cube skyscraper (144 cubes!)
            add(
                world,
                make_static(
                    &mut id_gen,
                    Vec3::new(0.0, -0.25, 0.0),
                    Vec3::new(22.0, 0.25, 22.0),
                    Quat::IDENTITY,
                    MAT_FLOOR,
                ),
            );
            let mut idx = 0u32;
            for y in 0..9 {
                for x in 0..4 {
                    for z in 0..4 {
                        let px = (x as f32 - 1.5) * 0.92;
                        let pz = -2.5 + (z as f32 - 1.5) * 0.92;
                        let py = 0.45 + y as f32 * 0.90;
                        add(
                            world,
                            make_box(
                                &mut id_gen,
                                Vec3::new(px, py, pz),
                                Vec3::splat(0.43),
                                Quat::IDENTITY,
                                cube_palette_mat(y + idx),
                            ),
                        );
                        idx += 1;
                    }
                }
            }
        }

        "bowling" => {
            // Long bowling lane + side rails
            add(
                world,
                make_static(&mut id_gen, Vec3::new(0.0, -0.25, -4.0), Vec3::new(6.0, 0.25, 22.0), Quat::IDENTITY, MAT_FLOOR),
            );
            for side in [-6.3, 6.3] {
                add(
                    world,
                    make_static(&mut id_gen, Vec3::new(side, 0.5, -4.0), Vec3::new(0.3, 0.75, 22.0), Quat::IDENTITY, MAT_STATIC_ACCENT),
                );
            }
            // Backstop wall
            add(
                world,
                make_static(&mut id_gen, Vec3::new(0.0, 1.5, -25.8), Vec3::new(6.3, 1.75, 0.3), Quat::IDENTITY, MAT_STATIC_ACCENT),
            );
            // Sloped ramp near player spawn
            add(
                world,
                make_static(
                    &mut id_gen,
                    Vec3::new(0.0, 0.55, 8.5),
                    Vec3::new(3.0, 0.15, 2.6),
                    Quat::from_rotation_x(0.24),
                    MAT_STATIC_ACCENT,
                ),
            );

            // 15 tall bowling pins in a classic 5-row triangle!
            for row in 0..5 {
                for col in 0..=row {
                    let x = (col as f32 - row as f32 * 0.5) * 1.15;
                    let z = -12.0 - row as f32 * 1.25;
                    let mat = if (row + col) % 2 == 0 { MAT_DOMINO } else { MAT_PIN_RED };
                    add(
                        world,
                        make_box(&mut id_gen, Vec3::new(x, 0.95, z), Vec3::new(0.24, 0.95, 0.24), Quat::IDENTITY, mat),
                    );
                }
            }

            // 3 heavy bowling balls ready to push!
            for i in -1..=1 {
                add(
                    world,
                    make_ball(&mut id_gen, Vec3::new(i as f32 * 2.1, 0.85, 2.5), 0.75, MAT_BALL_GOLD),
                );
            }
        }

        "domino" => {
            // Wide floor
            add(
                world,
                make_static(&mut id_gen, Vec3::new(0.0, -0.25, -2.0), Vec3::new(18.0, 0.25, 18.0), Quat::IDENTITY, MAT_FLOOR),
            );

            // 32 tall thin dominoes arranged in a sweeping S-curve!
            let count = 32;
            for i in 0..count {
                let t = i as f32 / (count - 1) as f32;
                let z = 3.0 - t * 18.0;
                let x = (t * std::f32::consts::TAU).sin() * 4.5;
                let dx = (t * std::f32::consts::TAU).cos() * std::f32::consts::TAU * 4.5;
                let dz = -18.0;
                let yaw = dx.atan2(dz);
                let mat = if i % 4 == 0 { MAT_CRATE_A } else { MAT_DOMINO };
                add(
                    world,
                    make_box(
                        &mut id_gen,
                        Vec3::new(x, 1.05, z),
                        Vec3::new(0.52, 1.05, 0.11),
                        Quat::from_rotation_y(yaw),
                        mat,
                    ),
                );
            }

            // Finale tower at the end of the S-curve
            for row in 0..4 {
                for col in 0..3 {
                    let x = (col as f32 - 1.0) * 0.95;
                    let y = 0.5 + row as f32 * 0.95;
                    add(
                        world,
                        make_box(&mut id_gen, Vec3::new(x, y, -16.5), Vec3::splat(0.45), Quat::IDENTITY, MAT_CRATE_B),
                    );
                }
            }
        }

        "parkour" => {
            // Base platform
            add(
                world,
                make_static(&mut id_gen, Vec3::new(0.0, -0.25, 4.0), Vec3::new(9.0, 0.25, 7.0), Quat::IDENTITY, MAT_FLOOR),
            );
            // Stepping stones & floating islands climbing upward
            let platforms = [
                (Vec3::new(-4.0, 0.7, -3.5), Vec3::new(2.4, 0.25, 2.4), Quat::IDENTITY),
                (Vec3::new(0.5, 1.7, -6.5), Vec3::new(2.4, 0.25, 2.4), Quat::IDENTITY),
                (Vec3::new(5.0, 2.8, -4.5), Vec3::new(2.4, 0.25, 2.4), Quat::IDENTITY),
                (Vec3::new(4.5, 3.9, 1.0), Vec3::new(2.2, 0.25, 2.8), Quat::from_rotation_x(-0.18)),
                (Vec3::new(0.0, 4.9, 2.5), Vec3::new(3.5, 0.25, 3.5), Quat::IDENTITY),
            ];
            for (pos, he, rot) in platforms {
                add(world, make_static(&mut id_gen, pos, he, rot, MAT_STATIC_ACCENT));
            }
            // Ramp back up from the base
            add(
                world,
                make_static(
                    &mut id_gen,
                    Vec3::new(-6.2, 0.9, 0.5),
                    Vec3::new(1.8, 0.18, 3.8),
                    Quat::from_rotation_x(0.28),
                    MAT_STATIC_ACCENT,
                ),
            );
            // Elevated crate pile at the summit
            for i in 0..8 {
                let x = ((i % 2) as f32 - 0.5) * 1.1;
                let y = 5.6 + (i / 2) as f32 * 0.95;
                let mat = if i % 2 == 0 { MAT_CRATE_A } else { MAT_BALL_GOLD };
                if i == 7 {
                    add(world, make_ball(&mut id_gen, Vec3::new(0.0, y + 0.3, 2.5), 0.55, MAT_BALL_GOLD));
                } else {
                    add(world, make_box(&mut id_gen, Vec3::new(x, y, 2.5), Vec3::splat(0.44), Quat::IDENTITY, mat));
                }
            }
        }

        "chaos" => {
            // Walled physics pit
            add(
                world,
                make_static(&mut id_gen, Vec3::new(0.0, -0.25, 0.0), Vec3::new(14.0, 0.25, 14.0), Quat::IDENTITY, MAT_FLOOR),
            );
            let walls = [
                (Vec3::new(0.0, 1.2, -13.7), Vec3::new(14.0, 1.4, 0.3)),
                (Vec3::new(0.0, 1.2, 13.7), Vec3::new(14.0, 1.4, 0.3)),
                (Vec3::new(-13.7, 1.2, 0.0), Vec3::new(0.3, 1.4, 14.0)),
                (Vec3::new(13.7, 1.2, 0.0), Vec3::new(0.3, 1.4, 14.0)),
            ];
            for (p, he) in walls {
                add(world, make_static(&mut id_gen, p, he, Quat::IDENTITY, MAT_STATIC_ACCENT));
            }
            // Giant 4-tier pyramid (30 crates + 8 bouncy spheres!)
            for tier in 0..4 {
                let side = 4 - tier;
                for x in 0..side {
                    for z in 0..side {
                        let px = (x as f32 - (side - 1) as f32 * 0.5) * 1.02;
                        let pz = -2.0 + (z as f32 - (side - 1) as f32 * 0.5) * 1.02;
                        let py = 0.52 + tier as f32 * 0.96;
                        let mat = match (x + z + tier) % 3 {
                            0 => MAT_CRATE_A,
                            1 => MAT_CRATE_B,
                            _ => MAT_DOMINO,
                        };
                        add(world, make_box(&mut id_gen, Vec3::new(px, py, pz), Vec3::splat(0.45), Quat::IDENTITY, mat));
                    }
                }
            }
            for i in 0..8 {
                let a = (i as f32 / 8.0) * std::f32::consts::TAU;
                add(
                    world,
                    make_ball(
                        &mut id_gen,
                        Vec3::new(a.cos() * 5.5, 2.5 + (i % 3) as f32 * 1.2, -2.0 + a.sin() * 5.5),
                        0.52,
                        MAT_BALL_GOLD,
                    ),
                );
            }
        }

        _ => {
            // Default `"arena"` showcase map
            add(
                world,
                make_static(&mut id_gen, Vec3::new(0.0, -0.25, 0.0), Vec3::new(18.0, 0.25, 18.0), Quat::IDENTITY, MAT_FLOOR),
            );
            // Side ramp
            add(
                world,
                make_static(
                    &mut id_gen,
                    Vec3::new(-8.0, 0.7, 1.0),
                    Vec3::new(2.4, 0.16, 4.0),
                    Quat::from_rotation_x(0.26),
                    MAT_STATIC_ACCENT,
                ),
            );

            // Three pedestals + showcase `.glb` props
            let props = [
                (Vec3::new(-5.5, 1.7, -5.0), MESH_GLB_0),
                (Vec3::new(0.0, 1.9, -6.5), MESH_GLB_1),
                (Vec3::new(5.5, 1.7, -5.0), MESH_GLB_2),
            ];
            for (pos, mesh) in props {
                add(
                    world,
                    make_static(&mut id_gen, Vec3::new(pos.x, 0.35, pos.z), Vec3::new(1.1, 0.35, 1.1), Quat::IDENTITY, MAT_STATIC_ACCENT),
                );
                let cur = id_gen;
                id_gen += 1;
                add(
                    world,
                    NetSpawnDesc {
                        net_id: NetId(cur),
                        owner: PeerId::SERVER,
                        archetype: ARCH_PROP_SPIN,
                        mesh,
                        material: MAT_WHITE,
                        half_extents: [1.0, 1.0, 1.0],
                        pos: pos.to_array(),
                        rot: QuantizedQuat::from_quat(Quat::IDENTITY),
                        linvel: [0.0; 3],
                        is_dynamic: false,
                    },
                );
            }

            // Central crate tower + 2 bouncy spheres
            for i in 0..9 {
                let col = (i % 3) as f32 - 1.0;
                let row = (i / 3) as f32;
                let pos = Vec3::new(col * 0.98, 0.55 + row * 1.0, -0.5);
                if i == 8 {
                    add(world, make_ball(&mut id_gen, pos, 0.5, MAT_BALL_GOLD));
                } else {
                    let mat = if i % 2 == 0 { MAT_CRATE_A } else { MAT_CRATE_B };
                    add(world, make_box(&mut id_gen, pos, Vec3::splat(0.45), Quat::IDENTITY, mat));
                }
            }
            add(world, make_ball(&mut id_gen, Vec3::new(3.2, 1.5, 0.8), 0.55, MAT_BALL_GOLD));
        }
    }

    if spawn_player_1 {
        let _ = ensure_player_entity(world, 1);
    }
}

/// Spawns a single crate, ball, or mini-tower on the server/solo world and returns its `NetSpawnDesc`s.
pub fn spawn_dynamic_batch(world: &mut ApproxWorld, base: Vec3, kind: u8) -> Vec<NetSpawnDesc> {
    let mut out = Vec::new();
    let mut nid = next_free_net_id(world);
    match kind {
        0 => {
            let desc = NetSpawnDesc {
                net_id: NetId(nid),
                owner: PeerId::SERVER,
                archetype: ARCH_BOX,
                mesh: MESH_UNIT_CUBE,
                material: if nid.is_multiple_of(2) { MAT_CRATE_A } else { MAT_CRATE_B },
                half_extents: [0.45, 0.45, 0.45],
                pos: base.to_array(),
                rot: QuantizedQuat::from_quat(Quat::IDENTITY),
                linvel: [0.0; 3],
                is_dynamic: true,
            };
            spawn_from_desc(world, &desc, None);
            out.push(desc);
        }
        1 => {
            let desc = NetSpawnDesc {
                net_id: NetId(nid),
                owner: PeerId::SERVER,
                archetype: ARCH_BALL,
                mesh: MESH_UNIT_BALL,
                material: MAT_BALL_GOLD,
                half_extents: [0.5, 0.5, 0.5],
                pos: base.to_array(),
                rot: QuantizedQuat::from_quat(Quat::IDENTITY),
                linvel: [0.0; 3],
                is_dynamic: true,
            };
            spawn_from_desc(world, &desc, None);
            out.push(desc);
        }
        2 => {
            for i in 0..9 {
                let col = (i % 3) as f32 - 1.0;
                let row = (i / 3) as f32;
                let pos = base + Vec3::new(col * 0.98, row * 1.0, 0.0);
                let desc = NetSpawnDesc {
                    net_id: NetId(nid),
                    owner: PeerId::SERVER,
                    archetype: if i == 8 { ARCH_BALL } else { ARCH_BOX },
                    mesh: if i == 8 { MESH_UNIT_BALL } else { MESH_UNIT_CUBE },
                    material: if i == 8 {
                        MAT_BALL_GOLD
                    } else {
                        cube_palette_mat(nid)
                    },
                    half_extents: [0.44, 0.44, 0.44],
                    pos: pos.to_array(),
                    rot: QuantizedQuat::from_quat(Quat::IDENTITY),
                    linvel: [0.0; 3],
                    is_dynamic: true,
                };
                nid += 1;
                spawn_from_desc(world, &desc, None);
                out.push(desc);
            }
        }
        _ => {
            // `spawn rain`: 36 colorful cubes raining down in a 6x6 grid!
            for gx in 0..6 {
                for gz in 0..6 {
                    let pos = base
                        + Vec3::new(
                            (gx as f32 - 2.5) * 0.95,
                            3.0 + ((gx + gz) % 4) as f32 * 0.65,
                            (gz as f32 - 2.5) * 0.95,
                        );
                    let desc = NetSpawnDesc {
                        net_id: NetId(nid),
                        owner: PeerId::SERVER,
                        archetype: ARCH_BOX,
                        mesh: MESH_UNIT_CUBE,
                        material: cube_palette_mat(nid),
                        half_extents: [0.42, 0.42, 0.42],
                        pos: pos.to_array(),
                        rot: QuantizedQuat::from_quat(Quat::from_rotation_y(
                            (nid as f32) * 0.37,
                        )),
                        linvel: [0.0; 3],
                        is_dynamic: true,
                    };
                    nid += 1;
                    spawn_from_desc(world, &desc, None);
                    out.push(desc);
                }
            }
        }
    }
    out
}

//! Core ECS, custom multithreaded DAG scheduler, independent worlds, fixed tick,
//! deterministic snapshots, and zero-alloc `RenderSnapshot` bridge.

pub mod commands;
pub mod handle;
pub mod input;
pub mod math;
pub mod render_bridge;
pub mod resources;
pub mod schedule;
pub mod snapshot;
pub mod time;
pub mod world;

pub use commands::CommandBuffer;
pub use handle::{
    Handle, MaterialAsset, MaterialHandle, MeshAsset, MeshHandle, PaletteAsset, TextureAsset,
};
pub use input::{
    InputLog, PlayerId, PlayerInput, BTN_CROUCH, BTN_FIRE, BTN_INTERACT, BTN_JUMP, BTN_SPRINT,
};
pub use math::{
    Camera, GlobalTransform, Light, LightKind, Name, Parent, PrevGlobalTransform, PrevTransform,
    Transform,
};
pub use render_bridge::{
    triple_buffer, CameraSnapshot, DebugLine, LightSnapshot, RenderInstance, RenderSnapshot,
    TripleBufferReader, TripleBufferWriter,
};
pub use resources::{Events, Resources};
pub use schedule::{
    Access, ExclusiveSystem, FnExclusiveSystem, FnSystem, Schedule, ScheduleBuilder, Stage, System,
    SystemContext, SystemId,
};
pub use snapshot::{
    fnv1a_64, ComponentBlob, ComponentRegistry, EntitySnapshot, NetTypeId, ResourceSnapshot,
    SnapshotRing, WorldSnapshot, TYPE_CAMERA, TYPE_COLLIDER, TYPE_EXTERNAL_FORCE,
    TYPE_GLOBAL_TRANSFORM, TYPE_LIGHT, TYPE_MATERIAL_HANDLE, TYPE_MESH_HANDLE, TYPE_NAME,
    TYPE_NET_ID, TYPE_PARENT, TYPE_PHYSICS_MATERIAL, TYPE_PHYSICS_WORLD_RES,
    TYPE_PREV_GLOBAL_TRANSFORM, TYPE_PREV_TRANSFORM, TYPE_RIGID_BODY, TYPE_TRANSFORM,
    TYPE_VELOCITY,
};
pub use time::{DeterministicRng, FixedTimestep, TickId};
pub use world::{
    register_core_components, step_worlds_parallel, ApproxWorld, CorePlugin, Plugin,
    PrevTransformsSavedThisTick, PropagateTransformsSystem, SavePrevTransformsSystem, Simulation,
    SimulationBuilder, WorldId,
};

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;
    use serde::{Deserialize, Serialize};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
    struct Pos(f32);

    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
    struct Vel(f32);

    #[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
    struct Tag(u32);

    #[derive(Default)]
    struct CounterA(usize);

    #[derive(Default)]
    struct CounterB(usize);

    #[test]
    fn dag_scheduler_groups_disjoint_systems_into_parallel_wave() {
        let mut builder = ScheduleBuilder::new();

        // System 0 writes Pos, reads Vel
        builder.add_fn(
            Stage::Gameplay,
            "integrate_pos",
            Access::new()
                .write_component::<Pos>()
                .read_component::<Vel>()
                .write_resource::<CounterA>(),
            |ctx| {
                for (_, (pos, vel)) in ctx.query::<(&mut Pos, &Vel)>().iter() {
                    pos.0 += vel.0;
                }
                ctx.res_mut::<CounterA>().unwrap().0 += 1;
            },
        );

        // System 1 writes Tag, reads Vel -> NO conflict with System 0!
        builder.add_fn(
            Stage::Gameplay,
            "bump_tag",
            Access::new()
                .write_component::<Tag>()
                .read_component::<Vel>()
                .write_resource::<CounterB>(),
            |ctx| {
                for (_, (tag, vel)) in ctx.query::<(&mut Tag, &Vel)>().iter() {
                    tag.0 = tag.0.wrapping_add(vel.0 as u32);
                }
                ctx.res_mut::<CounterB>().unwrap().0 += 1;
            },
        );

        // System 2 reads Pos -> conflicts with System 0, must land in wave 1!
        builder.add_fn(
            Stage::Gameplay,
            "read_pos",
            Access::new()
                .read_component::<Pos>()
                .write_resource::<CounterA>(),
            |ctx| {
                let mut sum = 0.0;
                for (_, pos) in ctx.query::<&Pos>().iter() {
                    sum += pos.0;
                }
                if sum >= 0.0 {
                    ctx.res_mut::<CounterA>().unwrap().0 += 10;
                }
            },
        );

        let mut schedule = builder.build();
        let waves = schedule.stage_waves(Stage::Gameplay);
        assert_eq!(waves.len(), 2, "Expected 2 waves: [0, 1] and [2]");
        assert_eq!(waves[0], vec![0, 1]);
        assert_eq!(waves[1], vec![2]);

        let mut world = ApproxWorld::new(WorldId(1));
        world.resources.insert(CounterA::default());
        world.resources.insert(CounterB::default());
        for i in 0..100 {
            world.ecs.spawn((Pos(i as f32), Vel(2.0), Tag(0)));
        }

        schedule.run_tick(&mut world, false);
        assert_eq!(world.resources.get::<CounterA>().unwrap().0, 11);
        assert_eq!(world.resources.get::<CounterB>().unwrap().0, 1);
        assert_eq!(world.tick, TickId(1));
    }

    #[test]
    fn deterministic_command_buffer_order_across_parallel_systems() {
        let run_once = || -> Vec<u32> {
            let mut builder = ScheduleBuilder::new();
            let barrier = Arc::new(AtomicUsize::new(0));

            for i in 0..4u32 {
                let b = Arc::clone(&barrier);
                builder.add_fn(
                    Stage::Gameplay,
                    "spawner",
                    Access::new(),
                    move |ctx| {
                        // Spin slightly in reverse order to perturb thread timing
                        b.fetch_add(1, Ordering::SeqCst);
                        for _ in 0..(4 - i) * 50 {
                            std::hint::spin_loop();
                        }
                        ctx.commands.spawn((Tag(i * 10 + 1),));
                        ctx.commands.spawn((Tag(i * 10 + 2),));
                    },
                );
            }

            let mut schedule = builder.build();
            assert_eq!(schedule.stage_waves(Stage::Gameplay).len(), 1);

            let mut world = ApproxWorld::new(WorldId(1));
            schedule.run_tick(&mut world, false);

            let mut pairs: Vec<(u64, u32)> = world
                .ecs
                .query::<&Tag>()
                .iter()
                .map(|(e, t)| (e.to_bits().get(), t.0))
                .collect();
            pairs.sort_by_key(|&(bits, _)| bits);
            pairs.into_iter().map(|(_, tag)| tag).collect()
        };

        let first = run_once();
        for _ in 0..10 {
            assert_eq!(first, run_once());
        }
        assert_eq!(first, vec![1, 2, 11, 12, 21, 22, 31, 32]);
    }

    #[test]
    fn independent_worlds_and_snapshot_rollback() {
        let mut w1 = ApproxWorld::new(WorldId(1)).with_seed(42);
        let mut w2 = ApproxWorld::new(WorldId(2)).with_seed(42);

        for w in [&mut w1, &mut w2] {
            w.registry.register_component::<Vel>(NetTypeId(200));
            for i in 0..16 {
                w.ecs.spawn((
                    Transform::from_xyz(i as f32, 0.0, 0.0),
                    Vel((i + 1) as f32 * 0.5),
                ));
            }
        }

        let make_sched = || {
            let mut b = ScheduleBuilder::new();
            CorePlugin.build(&mut ApproxWorld::new(WorldId(0)), &mut b);
            b.add_fn(
                Stage::Gameplay,
                "move",
                Access::new()
                    .write_component::<Transform>()
                    .read_component::<Vel>(),
                |ctx| {
                    let dt = ctx.fixed_dt();
                    for (_, (t, v)) in ctx.query::<(&mut Transform, &Vel)>().iter() {
                        t.position += Vec3::new(v.0 * dt, 0.0, 0.0);
                    }
                },
            );
            b.build()
        };

        let mut s1 = make_sched();
        let mut s2 = make_sched();

        for tick in 0..40 {
            if tick == 20 {
                w1.record_snapshot().unwrap();
            }
            step_worlds_parallel(&mut [(&mut w1, &mut s1), (&mut w2, &mut s2)], false);
        }

        let target_hash = w1.state_hash();
        assert_eq!(target_hash, w2.state_hash());

        // Rollback w1 to tick 20 and replay ticks 20..40
        w1.rollback_to(TickId(20)).unwrap();
        assert_eq!(w1.tick, TickId(20));
        for _ in 20..40 {
            s1.run_tick(&mut w1, false);
        }
        assert_eq!(w1.tick, TickId(40));
        assert_eq!(w1.state_hash(), target_hash);
    }

    #[test]
    fn triple_buffer_handoff_preserves_latest() {
        let (mut writer, mut reader) = triple_buffer::<RenderSnapshot>();
        {
            let back = writer.back_mut();
            back.tick = TickId(7);
            back.alpha = 0.5;
        }
        writer.publish();
        let read1 = reader.read();
        assert_eq!(read1.tick, TickId(7));
        assert_eq!(read1.alpha, 0.5);

        // Overwrite twice before reading; reader should jump straight to latest (tick 9)
        writer.back_mut().tick = TickId(8);
        writer.publish();
        writer.back_mut().tick = TickId(9);
        writer.publish();

        let read2 = reader.read();
        assert_eq!(read2.tick, TickId(9));
    }

    #[test]
    fn parent_hierarchy_and_prev_global_transform_survive_rollback() {
        let mut sim = Simulation::builder(WorldId(7))
            .with_seed(99)
            .with_snapshot_capacity(32)
            .build();

        let parent = sim.world.ecs.spawn((Transform::from_xyz(1.0, 0.0, 0.0),));
        let child = sim
            .world
            .ecs
            .spawn((Transform::from_xyz(0.0, 2.0, 0.0), Parent(parent)));

        sim.step(false);
        sim.world.record_snapshot().unwrap();
        let snap_tick = sim.world.tick;

        // Mutate parent position and step forward
        sim.world.ecs.get::<&mut Transform>(parent).unwrap().position.x = 10.0;
        sim.step(false);
        let gt_moved = sim.world.ecs.get::<&GlobalTransform>(child).unwrap().0;
        assert!((gt_moved.w_axis.x - 10.0).abs() < 1e-4);
        assert!((gt_moved.w_axis.y - 2.0).abs() < 1e-4);

        // Rollback to snapshot and verify Parent + GlobalTransform restored cleanly
        sim.world.rollback_to(snap_tick).unwrap();
        let restored_parent = sim.world.ecs.get::<&Parent>(child).unwrap().0;
        assert_eq!(restored_parent, parent);
        let gt_restored = sim.world.ecs.get::<&GlobalTransform>(child).unwrap().0;
        assert!((gt_restored.w_axis.x - 1.0).abs() < 1e-4);
    }

    #[test]
    #[should_panic(expected = "Cycle detected")]
    fn dag_scheduler_detects_explicit_dependency_cycles() {
        let mut b = ScheduleBuilder::new();
        let s0 = b.add_fn(Stage::Gameplay, "a", Access::new(), |_| {});
        let s1 = b.add_fn(Stage::Gameplay, "b", Access::new(), |_| {});
        b.order(s0, s1);
        b.order(s1, s0);
        let _ = b.build();
    }

    #[test]
    fn input_log_sanitizes_and_schedule_describes_waves() {
        let mut log = InputLog::new(16);
        let bad = PlayerInput {
            move_axis: [f32::NAN, 99.0],
            yaw: f32::INFINITY,
            pitch: -10.0,
            buttons: BTN_JUMP,
        };
        log.record(TickId(1), PlayerId(1), bad);
        let clean = log.get(TickId(1), PlayerId(1)).unwrap();
        assert_eq!(clean.move_axis, [0.0, 1.0]);
        assert_eq!(clean.yaw, 0.0);
        assert!(clean.pitch >= -1.55);

        let sim = Simulation::builder(WorldId(1)).build();
        let desc = sim.schedule.describe();
        assert!(desc.contains("Input:"));
        assert!(desc.contains("Transform:"));
    }

    #[test]
    fn input_log_ignores_stale_tick_for_latest_per_player() {
        let mut log = InputLog::new(32);
        let newer = PlayerInput {
            move_axis: [1.0, 0.0],
            buttons: BTN_SPRINT,
            ..Default::default()
        };
        let older = PlayerInput {
            move_axis: [-1.0, 0.0],
            buttons: 0,
            ..Default::default()
        };
        log.record(TickId(10), PlayerId(1), newer);
        // Out-of-order older packet arrives later
        log.record(TickId(8), PlayerId(1), older);

        let fallback = log.get_or_latest(TickId(11), PlayerId(1));
        assert_eq!(fallback.move_axis, [1.0, 0.0]);
        assert_eq!(fallback.buttons, BTN_SPRINT);
    }
}

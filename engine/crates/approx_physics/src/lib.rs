//! Deterministic 3D physics integration built on `rapier3d`.
//!
//! Uses `enhanced-determinism` + `serde-serialize` by default so physics state is
//! bit-exact across rollbacks and serialized directly into `approx_core::WorldSnapshot`.

pub mod components;
pub mod physics_world;

pub use components::{
    Collider, ColliderShape, CollisionEvent, ExternalForce, RaycastHit, RigidBody, RigidBodyType,
    SpatialQueryFilter, Velocity,
};
pub use physics_world::{PhysicsStepSystem, PhysicsWorld};

use approx_core::{
    ApproxWorld, Events, Plugin, ScheduleBuilder, Stage, TYPE_COLLIDER, TYPE_EXTERNAL_FORCE,
    TYPE_PHYSICS_WORLD_RES, TYPE_RIGID_BODY, TYPE_VELOCITY,
};
use glam::Vec3;

/// Plugin installing deterministic 3D physics into an `ApproxWorld` and `ScheduleBuilder`.
pub struct PhysicsPlugin {
    pub gravity: Vec3,
}

impl Default for PhysicsPlugin {
    fn default() -> Self {
        Self {
            gravity: Vec3::new(0.0, -9.81, 0.0),
        }
    }
}

impl PhysicsPlugin {
    pub fn with_gravity(gravity: Vec3) -> Self {
        Self { gravity }
    }
}

impl Plugin for PhysicsPlugin {
    fn name(&self) -> &'static str {
        "PhysicsPlugin"
    }

    fn build(&self, world: &mut ApproxWorld, schedule: &mut ScheduleBuilder) {
        world
            .registry
            .register_component::<RigidBody>(TYPE_RIGID_BODY);
        world.registry.register_component::<Collider>(TYPE_COLLIDER);
        world.registry.register_component::<Velocity>(TYPE_VELOCITY);
        world
            .registry
            .register_component::<ExternalForce>(TYPE_EXTERNAL_FORCE);
        world
            .registry
            .register_resource::<PhysicsWorld>(TYPE_PHYSICS_WORLD_RES);

        world.resources.insert(PhysicsWorld::new(self.gravity));
        world.resources.insert(Events::<CollisionEvent>::new());

        schedule.add_exclusive(Stage::Physics, PhysicsStepSystem);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use approx_core::{CorePlugin, TickId, Transform, WorldId};

    #[test]
    fn deterministic_physics_1000_ticks_and_rollback_at_500() {
        let mut world = ApproxWorld::new(WorldId(1))
            .with_seed(1337)
            .with_snapshot_capacity(1024);
        let mut builder = ScheduleBuilder::new();
        CorePlugin.build(&mut world, &mut builder);
        PhysicsPlugin::default().build(&mut world, &mut builder);
        let mut schedule = builder.build();

        // Ground plane
        world.ecs.spawn((
            Transform::from_xyz(0.0, -0.5, 0.0),
            RigidBody::fixed(),
            Collider::cuboid(25.0, 0.5, 25.0),
        ));

        // Stack of 10 dynamic boxes with slight offsets to generate rich contacts
        for i in 0..10 {
            let x = (i as f32 % 3.0 - 1.0) * 0.15;
            world.ecs.spawn((
                Transform::from_xyz(x, 1.0 + i as f32 * 1.15, 0.0),
                RigidBody::dynamic(),
                Collider::cuboid(0.45, 0.45, 0.45),
                Velocity::ZERO,
            ));
        }

        // Run 1000 ticks, recording snapshot at tick 500
        for tick in 0..1000 {
            if tick == 500 {
                world.record_snapshot().expect("snapshot at 500");
            }
            schedule.run_tick(&mut world, false);
        }

        let hash_after_1000 = world.state_hash();

        // Rollback to tick 500 and replay ticks 500..1000
        world.rollback_to(TickId(500)).expect("rollback to 500");
        assert_eq!(world.tick, TickId(500));
        for _ in 500..1000 {
            schedule.run_tick(&mut world, false);
        }

        assert_eq!(world.tick, TickId(1000));
        assert_eq!(
            world.state_hash(),
            hash_after_1000,
            "Physics rollback must produce bit-exact identical state hash!"
        );
    }

    #[test]
    fn raycast_and_collision_events_work() {
        let mut world = ApproxWorld::new(WorldId(2));
        let mut builder = ScheduleBuilder::new();
        CorePlugin.build(&mut world, &mut builder);
        PhysicsPlugin::default().build(&mut world, &mut builder);
        let mut schedule = builder.build();

        let ground = world.ecs.spawn((
            Transform::from_xyz(0.0, -0.5, 0.0),
            RigidBody::fixed(),
            Collider::cuboid(10.0, 0.5, 10.0),
        ));
        let ball = world.ecs.spawn((
            Transform::from_xyz(0.0, 1.0, 0.0),
            RigidBody::dynamic(),
            Collider::ball(0.5),
            Velocity::ZERO,
        ));

        let mut saw_collision = false;
        for _ in 0..60 {
            schedule.run_tick(&mut world, false);
            let evs = world.resources.get::<Events<CollisionEvent>>().unwrap();
            if evs.read_current().iter().any(|e| {
                matches!(e, CollisionEvent::Started(a, b) if (*a == ground && *b == ball) || (*a == ball && *b == ground))
            }) {
                saw_collision = true;
            }
        }
        assert!(saw_collision, "Expected ball to collide with ground");

        let phys = world.resources.get::<PhysicsWorld>().unwrap();
        let hit = phys
            .raycast(Vec3::new(0.0, 5.0, 0.0), Vec3::NEG_Y, 20.0, true)
            .expect("Raycast should hit ball");
        assert_eq!(hit.entity, ball);
    }

    #[test]
    fn spatial_queries_work_immediately_after_rollback() {
        let mut sim = approx_core::Simulation::builder(WorldId(10))
            .with_snapshot_capacity(32)
            .add_plugin(PhysicsPlugin::default())
            .build();

        let target = sim.world.ecs.spawn((
            Transform::from_xyz(0.0, 1.0, 0.0),
            RigidBody::fixed(),
            Collider::cuboid(1.0, 1.0, 1.0),
        ));
        sim.step(false);
        sim.world.record_snapshot().unwrap();
        let t = sim.world.tick;
        sim.step_n(5, false);

        // Rollback restores PhysicsWorld from postcard bytes; query_pipeline MUST be valid immediately!
        sim.world.rollback_to(t).unwrap();
        let phys = sim.world.resources.get::<PhysicsWorld>().unwrap();
        let hit = phys
            .raycast(Vec3::new(0.0, 5.0, 0.0), Vec3::NEG_Y, 10.0, true)
            .expect("Raycast must work immediately after rollback without stepping");
        assert_eq!(hit.entity, target);

        let sweep = phys
            .shapecast_sphere(
                Vec3::new(0.0, 5.0, 0.0),
                0.4,
                Vec3::NEG_Y,
                10.0,
                SpatialQueryFilter::default(),
            )
            .expect("Sphere shapecast must hit after rollback");
        assert_eq!(sweep.entity, target);

        let overlaps = phys.overlap_sphere(
            Vec3::new(0.0, 1.5, 0.0),
            1.0,
            SpatialQueryFilter::default(),
        );
        assert_eq!(overlaps, vec![target]);
    }

    #[test]
    fn resting_bodies_sleep_and_external_impulse_wakes_them() {
        let mut sim = approx_core::Simulation::builder(WorldId(11))
            .add_plugin(PhysicsPlugin::default())
            .build();

        sim.world.ecs.spawn((
            Transform::from_xyz(0.0, -0.5, 0.0),
            RigidBody::fixed(),
            Collider::cuboid(20.0, 0.5, 20.0),
        ));
        let box_e = sim.world.ecs.spawn((
            Transform::from_xyz(0.0, 0.5, 0.0),
            RigidBody::dynamic(),
            Collider::cuboid(0.5, 0.5, 0.5),
            Velocity::ZERO,
            ExternalForce::default(),
        ));

        // Let the cube settle and go to sleep inside Rapier's island manager
        sim.step_n(240, false);
        assert!(
            sim.world
                .resources
                .get::<PhysicsWorld>()
                .unwrap()
                .is_sleeping(box_e),
            "Resting dynamic cube with Velocity component should sleep instead of waking every tick"
        );

        // Apply one-shot impulse via ExternalForce -> must wake and launch upward!
        sim.world
            .ecs
            .get::<&mut ExternalForce>(box_e)
            .unwrap()
            .apply_impulse(Vec3::new(0.0, 12.0, 0.0));
        sim.step_n(5, false);
        let y_after = sim.world.ecs.get::<&Transform>(box_e).unwrap().position.y;
        assert!(y_after > 0.8, "Impulse should wake and lift box (y={y_after})");
    }

    #[test]
    fn sensors_collision_groups_despawn_and_all_debug_shapes() {
        let mut sim = approx_core::Simulation::builder(WorldId(12))
            .add_plugin(PhysicsPlugin::default())
            .build();

        const GROUP_A: u32 = 1 << 0;
        const GROUP_B: u32 = 1 << 1;

        // Sensor trigger at origin (does not block motion)
        let sensor = sim.world.ecs.spawn((
            Transform::from_xyz(0.0, 0.5, 0.0),
            RigidBody::fixed(),
            Collider::cylinder(0.5, 1.0).as_sensor(),
        ));
        let capsule = sim.world.ecs.spawn((
            Transform::from_xyz(0.0, 2.0, 0.0),
            RigidBody::dynamic(),
            Collider::capsule_y(0.4, 0.3).with_collision_groups(GROUP_A, GROUP_A | GROUP_B),
            Velocity::ZERO,
        ));
        // Filtered-out solid platform in GROUP_B that only collides with GROUP_B (ignores GROUP_A!)
        let ghost_floor = sim.world.ecs.spawn((
            Transform::from_xyz(0.0, -0.5, 0.0),
            RigidBody::fixed(),
            Collider::cuboid(10.0, 0.5, 10.0).with_collision_groups(GROUP_B, GROUP_B),
        ));

        let mut entered_sensor = false;
        let mut hit_ghost_floor = false;
        for _ in 0..90 {
            sim.step(false);
            let evs = sim
                .world
                .resources
                .get::<Events<CollisionEvent>>()
                .unwrap();
            for ev in evs.read_current() {
                if let CollisionEvent::Started(a, b) = *ev {
                    if (a == sensor && b == capsule) || (a == capsule && b == sensor) {
                        entered_sensor = true;
                    }
                    if (a == ghost_floor && b == capsule) || (a == capsule && b == ghost_floor) {
                        hit_ghost_floor = true;
                    }
                }
            }
        }
        assert!(entered_sensor, "Capsule should trigger cylinder sensor");
        assert!(
            !hit_ghost_floor,
            "Collision groups should prevent capsule (GROUP_A) from colliding with GROUP_B-only floor"
        );
        // Capsule should have fallen right through both the sensor and the filtered floor
        let y_final = sim.world.ecs.get::<&Transform>(capsule).unwrap().position.y;
        assert!(y_final < -2.0, "Sensor & filtered floor must not block capsule (y={y_final})");

        // Verify debug lines cover cuboid + capsule + cylinder
        let lines = sim
            .world
            .resources
            .get::<PhysicsWorld>()
            .unwrap()
            .collect_debug_lines([0.0, 1.0, 0.0, 1.0]);
        assert!(lines.len() > 40, "Expected wireframe lines for cuboid, capsule, and cylinder");

        // Verify filtered raycast excluding sensors skips `sensor` and hits `ghost_floor`
        let hit = sim
            .world
            .resources
            .get::<PhysicsWorld>()
            .unwrap()
            .raycast_filtered(
                Vec3::new(0.0, 5.0, 0.0),
                Vec3::NEG_Y,
                20.0,
                true,
                SpatialQueryFilter {
                    exclude_sensors: true,
                    ..Default::default()
                },
            )
            .expect("Filtered raycast should skip sensor and hit floor");
        assert_eq!(hit.entity, ghost_floor);

        // Verify despawn removes body & collider cleanly from Rapier
        sim.world.ecs.despawn(capsule).unwrap();
        sim.step(false);
        let phys = sim.world.resources.get::<PhysicsWorld>().unwrap();
        assert!(phys.body_handle(capsule).is_none());
        assert!(phys.collider_handle(capsule).is_none());
    }
}

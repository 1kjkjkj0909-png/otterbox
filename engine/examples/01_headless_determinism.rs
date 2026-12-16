//! Example 01: Headless determinism, multithreaded DAG scheduling, independent worlds,
//! and 1000-tick physics rollback verification (zero GPU required).

use approximate::core::step_worlds_parallel;
use approximate::prelude::*;
use std::time::Instant;

fn create_tower_world(id: WorldId) -> (ApproxWorld, Schedule) {
    let mut world = ApproxWorld::new(id)
        .with_seed(0xC0FFEE)
        .with_hz(60.0)
        .with_snapshot_capacity(1024);

    let mut builder = ScheduleBuilder::new();
    CorePlugin.build(&mut world, &mut builder);
    PhysicsPlugin::default().build(&mut world, &mut builder);

    // Spawn static ground
    world.ecs.spawn((
        Transform::from_xyz(0.0, -0.5, 0.0),
        RigidBody::fixed(),
        Collider::cuboid(30.0, 0.5, 30.0),
    ));

    // Spawn a tower of 16 rigid-body cubes with slight deterministic offsets
    for i in 0..16 {
        let jitter = world.rng.range_f32(-0.08, 0.08);
        world.ecs.spawn((
            Transform::from_xyz(jitter, 0.6 + i as f32 * 1.05, -jitter * 0.5),
            RigidBody::dynamic(),
            Collider::cuboid(0.45, 0.45, 0.45),
            Velocity::ZERO,
        ));
    }

    (world, builder.build())
}

fn main() {
    println!("=== approximate :: 01_headless_determinism ===");
    let (mut world_a, mut sched_a) = create_tower_world(WorldId(1));
    let (mut world_b, mut sched_b) = create_tower_world(WorldId(2));

    let t0 = Instant::now();
    for tick in 0..1000u64 {
        if tick == 500 {
            let hash_500 = world_a.record_snapshot().expect("snapshot at tick 500");
            println!("Recorded World A snapshot at tick 500 (hash = {hash_500:#018x})");
        }
        // Step BOTH independent worlds in parallel across CPU cores!
        step_worlds_parallel(
            &mut [(&mut world_a, &mut sched_a), (&mut world_b, &mut sched_b)],
            false,
        );
    }
    let elapsed = t0.elapsed();

    let hash_a = world_a.state_hash();
    let hash_b = world_b.state_hash();
    println!(
        "1000 ticks x 2 parallel worlds finished in {:.2} ms ({:.0} world-ticks/sec)",
        elapsed.as_secs_f64() * 1000.0,
        2000.0 / elapsed.as_secs_f64()
    );
    println!("World A tick 1000 hash: {hash_a:#018x}");
    println!("World B tick 1000 hash: {hash_b:#018x}");
    assert_eq!(hash_a, hash_b, "Independent worlds must match bit-for-bit!");

    // Rollback World A to tick 500 and replay 500..1000
    world_a.rollback_to(TickId(500)).expect("rollback");
    for _ in 500..1000 {
        sched_a.run_tick(&mut world_a, false);
    }
    let replayed_hash = world_a.state_hash();
    println!("World A replayed tick 1000 hash: {replayed_hash:#018x}");
    assert_eq!(
        replayed_hash, hash_a,
        "Rollback + replay must match original bit-for-bit!"
    );
    println!("PASS: 100% bit-exact determinism & rollback verified!");
}

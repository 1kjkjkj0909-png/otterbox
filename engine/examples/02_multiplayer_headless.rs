//! Example 02: Headless high-ping multiplayer verification — 1 authoritative server + 2 clients
//! over `InMemoryNetwork` (200ms RTT, 30ms jitter, 10% packet loss) with deterministic `approx_physics`
//! and Cubic Hermite + Slerp snapshot interpolation.

use approximate::net::InMemoryTransport;
use approximate::prelude::*;
use std::collections::HashMap;

fn build_server_world() -> (ApproxWorld, Schedule) {
    let mut world = ApproxWorld::new(WorldId(0)).with_seed(2026).with_hz(60.0);
    NetServer::<InMemoryTransport>::register_components(&mut world);
    let mut builder = ScheduleBuilder::new();
    CorePlugin.build(&mut world, &mut builder);
    PhysicsPlugin::default().build(&mut world, &mut builder);

    world.ecs.spawn((
        Transform::from_xyz(0.0, -0.5, 0.0),
        RigidBody::fixed(),
        Collider::cuboid(25.0, 0.5, 25.0),
    ));
    world.ecs.spawn((
        NetId(1),
        Transform::from_xyz(-3.0, 0.6, 0.0),
        RigidBody::dynamic().with_locked_rotations(),
        Collider::ball(0.5),
        Velocity::ZERO,
    ));
    world.ecs.spawn((
        NetId(2),
        Transform::from_xyz(3.0, 0.6, 0.0),
        RigidBody::dynamic().with_locked_rotations(),
        Collider::ball(0.5),
        Velocity::ZERO,
    ));
    world.ecs.spawn((
        NetId(100),
        Transform::from_xyz(0.0, 0.6, 0.0),
        RigidBody::dynamic(),
        Collider::cuboid(0.5, 0.5, 0.5),
        Velocity::ZERO,
    ));

    builder.add_fn(
        Stage::Gameplay,
        "player_controller",
        Access::new()
            .read_component::<NetId>()
            .write_component::<Velocity>(),
        |ctx| {
            let tick = ctx.tick();
            for (_, (net_id, vel)) in ctx.query::<(&NetId, &mut Velocity)>().iter() {
                if net_id.0 <= 2 {
                    let inp = ctx.input_log().get_or_latest(tick, PlayerId(net_id.0));
                    vel.linear.x = inp.move_axis[0] * 6.0;
                    vel.linear.z = inp.move_axis[1] * 6.0;
                }
            }
        },
    );

    (world, builder.build())
}

fn collect_states(world: &ApproxWorld) -> Vec<NetEntityState> {
    let mut out = Vec::new();
    for (e, (nid, tf)) in world.ecs.query::<(&NetId, &Transform)>().iter() {
        let (lv, av) = world
            .ecs
            .get::<&Velocity>(e)
            .map(|v| (v.linear.to_array(), v.angular.to_array()))
            .unwrap_or(([0.0; 3], [0.0; 3]));
        out.push(NetEntityState {
            net_id: *nid,
            pos: tf.position.to_array(),
            rot: QuantizedQuat::from_quat(tf.rotation),
            linvel: lv,
            angvel: av,
        });
    }
    out
}

fn main() {
    println!("=== approximate :: 02_multiplayer_headless (200ms RTT, 30ms jitter, 10% loss) ===");
    let net = InMemoryNetwork::new(
        LinkConditioner {
            latency_ms: 100,
            jitter_ms: 30,
            loss_rate: 0.10,
        },
        42,
    );

    let mut server = NetServer::new(net.add_peer(PeerId::SERVER), ServerConfig::default());
    let mut client1 = NetClient::new(net.add_peer(PeerId(1)));
    let mut client2 = NetClient::new(net.add_peer(PeerId(2)));

    let (mut srv_w, mut srv_s) = build_server_world();
    let mut c1_w = ApproxWorld::new(WorldId(1)).with_hz(60.0);
    let mut c2_w = ApproxWorld::new(WorldId(2)).with_hz(60.0);

    let mut c1_remote: HashMap<NetId, Vec3> = HashMap::new();
    let mut c2_remote: HashMap<NetId, Vec3> = HashMap::new();

    client1.send_hello("Player1");
    client2.send_hello("Player2");

    let dt = 1.0 / 60.0;
    for step in 0..360u64 {
        let now_ms = step * 16;

        client1.poll(&mut c1_w, now_ms);
        client2.poll(&mut c2_w, now_ms);

        if client1.stats.connected {
            let inp = if step < 120 {
                PlayerInput {
                    move_axis: [1.0, 0.1],
                    ..Default::default()
                }
            } else {
                PlayerInput::default()
            };
            client1.record_and_send_input(&mut c1_w, inp);
            c1_w.tick = c1_w.tick.next();
            for s in client1.sample_remote_entities(dt) {
                c1_remote.insert(s.net_id, s.position);
            }
        }

        if client2.stats.connected {
            let inp = if step < 120 {
                PlayerInput {
                    move_axis: [-1.0, -0.1],
                    ..Default::default()
                }
            } else {
                PlayerInput::default()
            };
            client2.record_and_send_input(&mut c2_w, inp);
            c2_w.tick = c2_w.tick.next();
            for s in client2.sample_remote_entities(dt) {
                c2_remote.insert(s.net_id, s.position);
            }
        }

        server.poll_incoming(&mut srv_w, now_ms);
        srv_s.run_tick(&mut srv_w, false);
        let states = collect_states(&srv_w);
        server.broadcast_state_update(srv_w.tick, &states);
    }

    println!(
        "Client 1: RTT={}ms jitter={}ms interp_buf={}ms",
        client1.stats.rtt_ms, client1.stats.jitter_ms, client1.stats.interp_delay_ms
    );
    println!(
        "Client 2: RTT={}ms jitter={}ms interp_buf={}ms",
        client2.stats.rtt_ms, client2.stats.jitter_ms, client2.stats.interp_delay_ms
    );

    let srv_crate = srv_w
        .ecs
        .query::<(&NetId, &Transform)>()
        .iter()
        .find(|(_, (n, _))| n.0 == 100)
        .map(|(_, (_, t))| t.position)
        .unwrap();
    let e1 = (srv_crate - c1_remote[&NetId(100)]).length();
    let e2 = (srv_crate - c2_remote[&NetId(100)]).length();
    println!("Shared physics crate NetId(100): server={srv_crate:.3} | err_c1={e1:.4} | err_c2={e2:.4}");
    assert!(e1 < 0.05 && e2 < 0.05, "High-ping interpolation diverged!");
    println!("PASS: High-ping (200ms + 10% loss) Hermite interpolation converged smoothly!");
}

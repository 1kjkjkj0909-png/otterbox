//! Example 04: Native UDP Multiplayer demo (listen-server by default, or `--server` / `--client`).
//!
//! For the full interactive console + 5 physics test maps + UDP hosting, run `cargo otterbox`.

use approximate::prelude::*;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn build_arena(world: &mut ApproxWorld, schedule: &mut ScheduleBuilder) {
    NetServer::<UdpTransport>::register_components(world);
    PhysicsPlugin::default().build(world, schedule);

    schedule.add_fn(
        Stage::Gameplay,
        "mp_player_move",
        Access::new()
            .read_component::<NetId>()
            .write_component::<Velocity>(),
        |ctx| {
            let tick = ctx.tick();
            for (_, (nid, vel)) in ctx.query::<(&NetId, &mut Velocity)>().iter() {
                if nid.0 >= 1 && nid.0 <= 8 {
                    let inp = ctx.input_log().get_or_latest(tick, PlayerId(nid.0));
                    vel.linear.x = inp.move_axis[0] * 7.0;
                    vel.linear.z = inp.move_axis[1] * 7.0;
                    if inp.is_pressed(approximate::core::BTN_JUMP) && vel.linear.y.abs() < 0.05 {
                        vel.linear.y = 6.5;
                    }
                }
            }
        },
    );

    world.ecs.spawn((
        Transform::from_xyz(0.0, 8.5, 11.5).looking_at(Vec3::new(0.0, 0.5, -1.0), Vec3::Y),
        Camera::default(),
    ));
    world.ecs.spawn((
        Transform::from_xyz(8.0, 14.0, 6.0).looking_at(Vec3::ZERO, Vec3::Y),
        Light {
            kind: LightKind::Directional,
            color: Vec3::ONE,
            intensity: 1.0,
        },
    ));
    world.ecs.spawn((
        Transform::from_xyz(0.0, -0.5, 0.0),
        RigidBody::fixed(),
        Collider::cuboid(20.0, 0.5, 20.0),
        MeshHandle(Handle::new(0, 1)),
        MaterialHandle(Handle::new(0, 1)),
    ));
    for (nid, x, mat) in [(1u32, -2.5f32, 1u32), (2, 2.5, 2)] {
        world.ecs.spawn((
            NetId(nid),
            Transform::from_xyz(x, 0.7, 0.0),
            RigidBody::dynamic().with_locked_rotations(),
            Collider::ball(0.5),
            Velocity::ZERO,
            MeshHandle(Handle::new(1, 1)),
            MaterialHandle(Handle::new(mat, 1)),
        ));
    }
    for i in 0..4u32 {
        world.ecs.spawn((
            NetId(100 + i),
            Transform::from_xyz((i as f32 - 1.5) * 1.3, 0.6 + (i % 2) as f32 * 1.1, -2.0),
            RigidBody::dynamic(),
            Collider::cuboid(0.45, 0.45, 0.45),
            Velocity::ZERO,
            MeshHandle(Handle::new(2, 1)),
            MaterialHandle(Handle::new(3, 1)),
        ));
    }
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

fn run_headless_server(bind_addr: String) {
    let transport = UdpTransport::bind_server(&bind_addr).expect("bind UDP server");
    let local = transport.local_addr().unwrap();
    println!("[SERVER] Authoritative UDP server listening on {local}");

    let mut server = NetServer::new(transport, ServerConfig::default());
    let mut world = ApproxWorld::new(WorldId(0)).with_hz(60.0);
    let mut builder = ScheduleBuilder::new();
    CorePlugin.build(&mut world, &mut builder);
    build_arena(&mut world, &mut builder);
    let mut schedule = builder.build();

    let start = Instant::now();
    let mut last = Instant::now();
    loop {
        let now = Instant::now();
        let dt = (now - last).as_secs_f32();
        last = now;
        let now_ms = start.elapsed().as_millis() as u64;

        server.poll_incoming(&mut world, now_ms);
        for joined in server.take_joined_peers() {
            println!("[SERVER] Peer {:?} connected at tick {}", joined, world.tick.0);
        }

        let steps = world.timestep.accumulate(dt);
        for _ in 0..steps {
            let simulated_tick = world.tick;
            schedule.run_tick(&mut world, false);
            let states = collect_states(&world);
            server.broadcast_state_update(simulated_tick, &states);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn run_client_window(server_addr: SocketAddr, title: String) {
    let transport = UdpTransport::bind_client(server_addr).expect("bind UDP client");
    let mut net_client = NetClient::new(transport);
    net_client.send_hello("ApproxPlayer");
    let net_client = Arc::new(Mutex::new(net_client));
    let net_for_tick = Arc::clone(&net_client);
    let net_for_ui = Arc::clone(&net_client);

    let app = App::new(AppConfig {
        title,
        width: 1280,
        height: 720,
        fixed_hz: 60.0,
        threaded_simulation: true,
        show_debug_ui: true,
        enable_fly_camera: false,
    })
    .with_render_config(RenderConfig {
        mode: RenderMode::TexelSplatting,
        cubemap_resolution: 256,
        ..Default::default()
    })
    .add_plugin(NetPlugin::default())
    .on_setup(|ctx| {
        build_arena(ctx.world, ctx.schedule);

        let _ = ctx
            .renderer
            .assets
            .upload_mesh(ctx.device, &CpuMesh::cuboid(20.0, 0.5, 20.0));
        let _ = ctx
            .renderer
            .assets
            .upload_mesh(ctx.device, &CpuMesh::sphere(0.5, 14, 20));
        let _ = ctx
            .renderer
            .assets
            .upload_mesh(ctx.device, &CpuMesh::cuboid(0.45, 0.45, 0.45));

        let _ = ctx
            .renderer
            .assets
            .add_material(MaterialData::color(0.20, 0.24, 0.30));
        let _ = ctx
            .renderer
            .assets
            .add_material(MaterialData::color(0.28, 0.72, 0.96));
        let _ = ctx
            .renderer
            .assets
            .add_material(MaterialData::color(0.95, 0.40, 0.32));
        let _ = ctx
            .renderer
            .assets
            .add_material(MaterialData::color(0.92, 0.72, 0.28));
    })
    .on_tick(move |world, live_input, now_ms| {
        let mut client = net_for_tick.lock().unwrap();
        let dt = world.timestep.fixed_dt;
        client.poll(world, now_ms);

        let net_map: HashMap<NetId, Entity> = world
            .ecs
            .query::<&NetId>()
            .iter()
            .map(|(e, n)| (*n, e))
            .collect();

        let samples = client.sample_remote_entities(dt);
        if let Some(mut phys) = world.resources.remove::<PhysicsWorld>() {
            for s in &samples {
                if let Some(&e) = net_map.get(&s.net_id) {
                    if let Ok(mut tf) = world.ecs.get::<&mut Transform>(e) {
                        tf.position = s.position;
                        tf.rotation = s.rotation;
                    }
                    phys.set_body_state(e, s.position, s.rotation, s.linear_velocity, s.angular_velocity);
                }
            }
            world.resources.insert(phys);
        }

        let mut inp = PlayerInput::default();
        if live_input.key(KeyCode::KeyW) {
            inp.move_axis[1] -= 1.0;
        }
        if live_input.key(KeyCode::KeyS) {
            inp.move_axis[1] += 1.0;
        }
        if live_input.key(KeyCode::KeyA) {
            inp.move_axis[0] -= 1.0;
        }
        if live_input.key(KeyCode::KeyD) {
            inp.move_axis[0] += 1.0;
        }
        inp.set_button(approximate::core::BTN_JUMP, live_input.key(KeyCode::Space));
        client.record_and_send_input(world, inp);

        world.resources.insert(NetTelemetry {
            active: client.stats.connected,
            rtt_ms: client.stats.rtt_ms,
            rollbacks: client.stats.reconciles,
        });
    })
    .on_debug_ui(move |ui| {
        if let Ok(client) = net_for_ui.lock() {
            ui.heading("Multiplayer (UDP)");
            ui.label(format!(
                "Connected: {} | Peer: {:?} | RTT: {}ms (jitter {}ms, buf {}ms)",
                client.stats.connected,
                client.stats.peer_id,
                client.stats.rtt_ms,
                client.stats.jitter_ms,
                client.stats.interp_delay_ms
            ));
        }
    });

    if let Err(e) = app.run() {
        eprintln!("Client exited with error: {e}");
    }
}

fn main() {
    approximate::env_logger::init();
    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--server") {
        let addr = args
            .get(2)
            .cloned()
            .unwrap_or_else(|| "127.0.0.1:7777".to_string());
        run_headless_server(addr);
    } else if args.iter().any(|a| a == "--client") {
        let addr: SocketAddr = args
            .get(2)
            .map(|s| s.as_str())
            .unwrap_or("127.0.0.1:7777")
            .parse()
            .expect("valid socket address");
        run_client_window(addr, format!("approximate :: UDP Client -> {addr}"));
    } else {
        let addr_str = "127.0.0.1:7777".to_string();
        let bg_addr = addr_str.clone();
        std::thread::Builder::new()
            .name("approx-listen-server".to_string())
            .spawn(move || run_headless_server(bg_addr))
            .expect("spawn listen server");
        std::thread::sleep(Duration::from_millis(80));
        run_client_window(
            addr_str.parse().unwrap(),
            "approximate :: Listen-Server + UDP Client".to_string(),
        );
    }
}

//! `otterbox` — starter game built on `approximate` + external `approx_console`.

mod arena;
mod maps;
mod session;

use approx_console::{
    draw_console_ui, filter_items, CommandEnv, Console, ConsoleTelemetry, ConsoleTheme, LogLevel,
};
use approximate::prelude::*;
use arena::{register_arena_systems, upload_arena_assets};
use maps::{normalize_map_name, ALL_MAPS};
use session::{
    register_session_post_physics, CameraMode, SessionCommand, SessionHandle, SessionRuntime,
    SpawnKind,
};
use std::net::SocketAddr;

const OTTERBOX_BANNER: &str = r#"
  ___ _____ _____ _____ ____  ____   _____  __
 / _ \_   _|_   _| ____|  _ \| __ ) / _ \ \/ /
| | | || |   | | |  _| | |_) |  _ \| | | \  / 
| |_| || |   | | | |___|  _ <| |_) | |_| /  \ 
 \___/ |_|   |_| |_____|_| \_\____/ \___/_/\_\
"#;

const BOOT_CHECK: &str = r#"APPROX_CORE      Check   MULTITHREAD DAG     OK
PHYSICS          Check   RAPIER3D DET        OK
NET TRANSPORT    Check   MTU-UDP + HERMITE   OK
RENDERER         Check   TEXEL SPLATTING     OK
CONSOLE          Check   APPROX_CONSOLE      OK"#;

fn build_console(session: SessionHandle) -> Console {
    let mut console = Console::new("OTTERBOX")
        .with_theme(ConsoleTheme::amber())
        .with_open(false);

    console.push_banner(OTTERBOX_BANNER);
    for line in BOOT_CHECK.lines() {
        console.push_log(LogLevel::Ok, line);
    }

    // `test [map]` with live map autocomplete
    {
        let s = session.clone();
        console.register_with_completer(
            "test",
            "test [cubes|wall|stack|arena|bowling|domino|parkour|chaos]",
            "Start solo physics + Texel Splatting test map",
            |prev, prefix| {
                if !prev.is_empty() {
                    return Vec::new();
                }
                filter_items(prefix, ALL_MAPS, false)
            },
            move |args, ctx| {
                let map = match args.first() {
                    Some(name) => match normalize_map_name(name) {
                        Some(m) => m.to_string(),
                        None => {
                            ctx.err(format!(
                                "Unknown map `{name}`. Run `maps` to list available maps."
                            ));
                            return;
                        }
                    },
                    None => "cubes".to_string(),
                };
                if let Some(rc) = ctx.env.render_config.as_deref_mut() {
                    rc.show_grid = true;
                    rc.sky.enabled = true;
                }
                s.send(SessionCommand::StartSoloTest { map: map.clone() });
                *ctx.env.status_tag = format!("SOLO [{map}]");
            },
        );
    }

    // `map <name>` with live map autocomplete
    {
        let s = session.clone();
        console.register_with_completer(
            "map",
            "map <cubes|wall|stack|arena|bowling|domino|parkour|chaos>",
            "Switch physics test map (syncs to all connected friends when hosting)",
            |prev, prefix| {
                if !prev.is_empty() {
                    return Vec::new();
                }
                filter_items(prefix, ALL_MAPS, false)
            },
            move |args, ctx| {
                let Some(raw) = args.first() else {
                    ctx.info("Usage: map <arena|bowling|domino|parkour|chaos>");
                    return;
                };
                let Some(valid) = normalize_map_name(raw) else {
                    ctx.err(format!("Unknown map `{raw}`. Run `maps` to list."));
                    return;
                };
                if let Some(rc) = ctx.env.render_config.as_deref_mut() {
                    rc.show_grid = true;
                    rc.sky.enabled = true;
                }
                s.send(SessionCommand::ChangeMap {
                    map: valid.to_string(),
                });
            },
        );
    }

    // `maps`
    console.register(
        "maps",
        "maps",
        "List available physics test maps",
        |_args, ctx| {
            ctx.info("---- PHYSICS TEST MAPS ----");
            for &(id, desc) in ALL_MAPS {
                ctx.print(format!("{:<12} {desc}", id));
            }
        },
    );

    // `host [port] [map]` with port & map autocomplete
    {
        let s = session.clone();
        console.register_with_completer(
            "host",
            "host [port=7777] [map=arena]",
            "Host multiplayer server over UDP for friends to join",
            |prev, prefix| match prev.len() {
                0 => filter_items(
                    prefix,
                    &[
                        ("7777", "Default UDP port"),
                        ("27015", "Alt gaming UDP port"),
                    ],
                    true,
                ),
                1 => filter_items(prefix, ALL_MAPS, false),
                _ => Vec::new(),
            },
            move |args, ctx| {
                let port = args
                    .first()
                    .and_then(|v| v.parse::<u16>().ok())
                    .unwrap_or(7777);
                let map = match args.get(1) {
                    Some(name) => match normalize_map_name(name) {
                        Some(m) => m.to_string(),
                        None => {
                            ctx.err(format!("Unknown map `{name}`. Run `maps` to list."));
                            return;
                        }
                    },
                    None => "arena".to_string(),
                };
                if let Some(rc) = ctx.env.render_config.as_deref_mut() {
                    rc.show_grid = true;
                    rc.sky.enabled = true;
                }
                s.send(SessionCommand::Host {
                    port,
                    map: map.clone(),
                });
                *ctx.env.status_tag = format!("HOST :{port} [{map}]");
            },
        );
    }

    // `connect <ip:port>` / `join`
    for cmd_name in ["connect", "join"] {
        let s = session.clone();
        console.register_with_completer(
            cmd_name,
            format!("{cmd_name} <ip:port>"),
            "Connect to a hosted Otterbox UDP server",
            |prev, prefix| {
                if !prev.is_empty() {
                    return Vec::new();
                }
                filter_items(
                    prefix,
                    &[("127.0.0.1:7777", "Local loopback server")],
                    false,
                )
            },
            move |args, ctx| {
                let Some(raw) = args.first() else {
                    ctx.err("Usage: connect <ip:port>");
                    return;
                };
                let addr_str = if raw.contains(':') {
                    (*raw).to_string()
                } else {
                    format!("{raw}:7777")
                };
                match addr_str.parse::<SocketAddr>() {
                    Ok(addr) => {
                        if let Some(rc) = ctx.env.render_config.as_deref_mut() {
                            rc.show_grid = true;
                            rc.sky.enabled = true;
                        }
                        s.send(SessionCommand::Connect { addr });
                        *ctx.env.status_tag = format!("CLIENT {addr}");
                    }
                    Err(e) => ctx.err(format!("Invalid address `{addr_str}`: {e}")),
                }
            },
        );
    }

    // `disconnect` / `stop`
    for cmd_name in ["disconnect", "stop"] {
        let s = session.clone();
        console.register(
            cmd_name,
            cmd_name,
            "Leave current session and return to empty screen",
            move |_args, ctx| {
                if let Some(rc) = ctx.env.render_config.as_deref_mut() {
                    rc.show_grid = false;
                    rc.sky.enabled = false;
                }
                s.send(SessionCommand::Disconnect);
                *ctx.env.status_tag = "IDLE".to_string();
            },
        );
    }

    // `spawn <box|ball|tower|rain>`
    {
        let s = session.clone();
        console.register_with_completer(
            "spawn",
            "spawn <box|ball|tower|rain>",
            "Drop dynamic physics objects in the arena",
            |prev, prefix| {
                if !prev.is_empty() {
                    return Vec::new();
                }
                filter_items(
                    prefix,
                    &[
                        ("box", "Single dynamic crate"),
                        ("ball", "Bouncy gold physics sphere"),
                        ("tower", "9-piece stacked crate + ball tower"),
                        ("rain", "36-cube Shallot-style colorful avalanche"),
                    ],
                    false,
                )
            },
            move |args, ctx| match args.first().copied() {
                Some("box" | "crate") => s.send(SessionCommand::Spawn(SpawnKind::Box)),
                Some("ball" | "sphere") => s.send(SessionCommand::Spawn(SpawnKind::Ball)),
                Some("tower") => s.send(SessionCommand::Spawn(SpawnKind::Tower)),
                Some("rain" | "cubes") => s.send(SessionCommand::Spawn(SpawnKind::Rain)),
                _ => ctx.info("Usage: spawn <box|ball|tower|rain>"),
            },
        );
    }

    // `light <add|clear>` — spawn dynamic ECS point lights at camera position
    {
        let s = session.clone();
        console.register_with_completer(
            "light",
            "light <add [amber|cyan|red|green|white] | clear>",
            "Spawn or clear dynamic point lights in the scene",
            |prev, prefix| match prev {
                [] => filter_items(
                    prefix,
                    &[
                        ("add", "Drop a glowing point light at camera position"),
                        ("clear", "Remove all point lights"),
                    ],
                    true,
                ),
                ["add"] => filter_items(
                    prefix,
                    &[
                        ("amber", "Warm amber lantern light"),
                        ("cyan", "Cool cyan sci-fi light"),
                        ("red", "Red warning light"),
                        ("green", "Emerald green light"),
                        ("white", "Neutral bright white light"),
                    ],
                    false,
                ),
                _ => Vec::new(),
            },
            move |args, ctx| match args {
                ["add"] | ["add", "amber"] => s.send(SessionCommand::AddPointLight {
                    color: [1.0, 0.62, 0.22],
                    intensity: 2.2,
                    range: 16.0,
                }),
                ["add", "cyan"] => s.send(SessionCommand::AddPointLight {
                    color: [0.25, 0.80, 1.0],
                    intensity: 2.2,
                    range: 16.0,
                }),
                ["add", "red"] => s.send(SessionCommand::AddPointLight {
                    color: [1.0, 0.22, 0.18],
                    intensity: 2.2,
                    range: 16.0,
                }),
                ["add", "green"] => s.send(SessionCommand::AddPointLight {
                    color: [0.28, 1.0, 0.42],
                    intensity: 2.2,
                    range: 16.0,
                }),
                ["add", "white"] => s.send(SessionCommand::AddPointLight {
                    color: [1.0, 0.98, 0.95],
                    intensity: 2.2,
                    range: 18.0,
                }),
                ["clear"] => s.send(SessionCommand::ClearPointLights),
                _ => ctx.info("Usage: light <add [amber|cyan|red|green|white] | clear>"),
            },
        );
    }

    // `cam <follow|free>`
    {
        let s = session.clone();
        console.register_with_completer(
            "cam",
            "cam <follow|free>",
            "Switch between player follow camera and free-fly camera",
            |prev, prefix| {
                if !prev.is_empty() {
                    return Vec::new();
                }
                filter_items(
                    prefix,
                    &[
                        ("follow", "Third-person orbit camera around your player"),
                        ("free", "Free-fly spectator camera (WASD + Space/Ctrl + RMB)"),
                    ],
                    false,
                )
            },
            move |args, ctx| match args.first().copied() {
                Some("follow") => s.send(SessionCommand::SetCameraMode(CameraMode::Follow)),
                Some("free" | "fly") => s.send(SessionCommand::SetCameraMode(CameraMode::Free)),
                _ => ctx.info("Usage: cam <follow|free>"),
            },
        );
    }

    // `net` / `status`
    for cmd_name in ["net", "status"] {
        let s = session.clone();
        console.register(
            cmd_name,
            cmd_name,
            "Display simulation, physics & network diagnostics",
            move |_args, ctx| {
                let st = s.snapshot_status();
                ctx.info("---- SESSION STATUS ----");
                ctx.print(format!("ROLE       : {}   MAP: {}", st.role, st.map_name));
                if !st.bind_info.is_empty() {
                    ctx.print(format!("ENDPOINT   : {}", st.bind_info));
                }
                ctx.print(format!(
                    "SIMULATION : tick={}  entities={}  cam={}",
                    st.tick, st.entity_count, st.camera_mode
                ));
                if st.role == "HOST" || st.role == "CLIENT" {
                    ctx.print(format!(
                        "NETWORK    : connected={}  peer={}  peers={}",
                        st.connected, st.peer_id, st.peer_count
                    ));
                    ctx.print(format!(
                        "SMOOTHING  : rtt={}ms  jitter={}ms  interp_buf={}ms",
                        st.rtt_ms, st.jitter_ms, st.interp_delay_ms
                    ));
                    ctx.print(format!(
                        "PREDICTION : reconciles={}  time_scale={:.3}",
                        st.reconciles, st.time_scale
                    ));
                }
            },
        );
    }

    console
}

fn main() {
    approximate::env_logger::init();

    let args: Vec<String> = std::env::args().collect();
    let mut title = "otterbox".to_string();
    let mut win_w = 1280u32;
    let mut win_h = 720u32;
    let mut auto_start_sky = false;

    let (session_handle, mut session_runtime) = SessionRuntime::create();

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--title" => {
                if let Some(t) = args.get(i + 1) {
                    title = t.clone();
                    i += 1;
                }
            }
            "--size" => {
                if let Some(sz) = args.get(i + 1) {
                    if let Some((w, h)) = sz.split_once('x') {
                        if let (Ok(pw), Ok(ph)) = (w.parse::<u32>(), h.parse::<u32>()) {
                            win_w = pw.max(320);
                            win_h = ph.max(240);
                        }
                    }
                    i += 1;
                }
            }
            "--host" => {
                let port = args
                    .get(i + 1)
                    .filter(|s| !s.starts_with("--"))
                    .and_then(|s| s.parse::<u16>().ok())
                    .unwrap_or(7777);
                let map = args
                    .get(i + 2)
                    .filter(|s| !s.starts_with("--"))
                    .and_then(|s| normalize_map_name(s))
                    .unwrap_or("arena")
                    .to_string();
                session_handle.send(SessionCommand::Host { port, map });
                auto_start_sky = true;
                if title == "otterbox" {
                    title = format!("otterbox :: HOST :{port}");
                }
            }
            "--connect" => {
                if let Some(raw) = args.get(i + 1) {
                    let addr_str = if raw.contains(':') {
                        raw.clone()
                    } else {
                        format!("{raw}:7777")
                    };
                    if let Ok(addr) = addr_str.parse::<SocketAddr>() {
                        session_handle.send(SessionCommand::Connect { addr });
                        auto_start_sky = true;
                        if title == "otterbox" {
                            title = format!("otterbox :: CLIENT -> {addr}");
                        }
                    }
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    let mut console = build_console(session_handle.clone());

    let app = App::new(AppConfig {
        title,
        width: win_w,
        height: win_h,
        fixed_hz: 60.0,
        threaded_simulation: true,
        show_debug_ui: false,
        enable_fly_camera: false,
    })
    .with_render_config(RenderConfig {
        mode: RenderMode::TexelSplatting,
        cubemap_resolution: 256,
        grid_snap_size: 0.0,
        splat_scale: 1.06,
        surface_align_splats: false,
        lighting_mode: LightingMode::Cel,
        shading_bands: 6,
        oklab_posterize: true,
        bloom_intensity: 0.24,
        dithering_strength: 0.0,
        shadows_enabled: true,
        sky: SkyConfig {
            enabled: auto_start_sky,
            ..SkyConfig::preset(SkyPreset::Day)
        },
        outline_enabled: true,
        show_grid: auto_start_sky,
        show_debug_lines: false,
        clear_color: [0.025, 0.020, 0.014],
        ..Default::default()
    })
    .on_setup(|ctx| {
        upload_arena_assets(ctx.device, ctx.renderer);
        register_arena_systems(ctx.world, ctx.schedule, false);
        register_session_post_physics(ctx.world, ctx.schedule);
    })
    .on_tick(move |world, live_input, now_ms| {
        session_runtime.tick(world, live_input, now_ms);
    })
    .on_overlay(move |egui_ctx, octx| {
        if octx
            .just_pressed_keys
            .iter()
            .any(|k| matches!(k, KeyCode::Backquote | KeyCode::F1))
        {
            console.toggle();
        }

        for (is_err, msg) in session_handle.drain_logs() {
            let lvl = if is_err {
                LogLevel::Error
            } else if msg.starts_with("OK") {
                LogLevel::Ok
            } else {
                LogLevel::Info
            };
            console.push_log(lvl, msg);
        }

        let st = session_handle.snapshot_status();
        let mut status_tag = if st.role == "HOST" {
            format!("HOST [{}] {}p", st.map_name, st.peer_count)
        } else if st.role == "CLIENT" {
            if st.connected {
                format!(
                    "P{} [{}] {}ms (buf {}ms)",
                    st.peer_id, st.map_name, st.rtt_ms, st.interp_delay_ms
                )
            } else {
                "CONNECTING...".to_string()
            }
        } else if st.role == "SOLO" {
            format!("SOLO [{}]", st.map_name)
        } else {
            st.role.clone()
        };

        let render_summary = match octx.render_config.mode {
            RenderMode::TexelSplatting => format!("SPLAT {}px", octx.render_config.cubemap_resolution),
            RenderMode::StandardForward => "FORWARD".to_string(),
        };
        let net_summary = if st.role == "HOST" {
            Some(format!("HOST {}p | RTT {}ms", st.peer_count, st.rtt_ms))
        } else if st.role == "CLIENT" && st.connected {
            Some(format!(
                "P{} | RTT {}ms | BUF {}ms",
                st.peer_id, st.rtt_ms, st.interp_delay_ms
            ))
        } else {
            None
        };

        let telemetry = ConsoleTelemetry {
            fps: octx.telemetry.fps,
            frame_ms: octx.telemetry.frame_ms,
            tick: octx.telemetry.tick,
            tick_ms: octx.telemetry.tick_ms,
            instances: octx.render_stats.instances_drawn,
            cube_faces: octx.render_stats.visible_cubemap_faces,
            render_summary,
            net_summary,
        };

        let mut env = CommandEnv {
            render_config: Some(octx.render_config),
            draw_colliders: Some(octx.draw_colliders),
            request_exit: &mut octx.request_exit,
            status_tag: &mut status_tag,
        };

        let idle_hint = if st.is_idle { Some("[~]") } else { None };

        draw_console_ui(egui_ctx, &mut console, &telemetry, &mut env, idle_hint);

        octx.capture_input = console.open;
    });

    if let Err(e) = app.run() {
        eprintln!("otterbox exited with error: {e}");
    }
}

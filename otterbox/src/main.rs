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
                        (
                            "free",
                            "Free-fly spectator camera (WASD + Space/Ctrl + RMB)",
                        ),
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuPage {
    Home,
    Maps,
}

#[derive(Debug, PartialEq, Eq)]
enum MenuAction {
    Home,
    Maps,
    Start(String),
    Exit,
}

fn draw_game_menu(
    ctx: &egui::Context,
    page: MenuPage,
    selected_map: &mut usize,
    screen_height: f32,
) -> Option<MenuAction> {
    use egui::{Align, Color32, FontId, Frame, Layout, Margin, RichText, ScrollArea, Stroke};

    const AMBER: Color32 = Color32::from_rgb(244, 177, 78);
    const BRIGHT: Color32 = Color32::from_rgb(255, 218, 151);
    const MUTED: Color32 = Color32::from_rgb(142, 103, 55);
    const PANEL: Color32 = Color32::from_rgb(18, 13, 8);
    const BACKGROUND: Color32 = Color32::from_rgb(7, 6, 4);

    let mut action = None;
    egui::CentralPanel::default()
        .frame(Frame::NONE.fill(BACKGROUND))
        .show(ctx, |ui| {
            let screen = ui.max_rect();
            let painter = ui.painter();
            for row in 0..(screen.height() / 4.0) as usize {
                let y = screen.top() + row as f32 * 4.0;
                painter.hline(
                    screen.x_range(),
                    y,
                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(244, 177, 78, 7)),
                );
            }
            painter.rect_stroke(
                screen.shrink(14.0),
                egui::CornerRadius::ZERO,
                Stroke::new(1.0_f32, MUTED),
                egui::StrokeKind::Inside,
            );
            painter.text(
                screen.left_top() + egui::vec2(30.0, 24.0),
                egui::Align2::LEFT_TOP,
                "OTTERBOX // TERMINAL 01",
                FontId::monospace(13.0),
                AMBER,
            );
            if screen.width() > 650.0 {
                painter.text(
                    screen.right_top() + egui::vec2(-30.0, 24.0),
                    egui::Align2::RIGHT_TOP,
                    "LOCAL BUILD  |  1987",
                    FontId::monospace(13.0),
                    MUTED,
                );
            }
            painter.text(
                screen.left_bottom() + egui::vec2(30.0, -24.0),
                egui::Align2::LEFT_BOTTOM,
                "APPROX SYSTEMS  /  READY",
                FontId::monospace(12.0),
                MUTED,
            );

            ui.vertical_centered(|ui| {
                ui.add_space((screen.height() * 0.09).clamp(44.0, 72.0));
                Frame::new()
                    .fill(PANEL)
                    .stroke(Stroke::new(1.5_f32, AMBER))
                    .inner_margin(Margin::same(24))
                    .show(ui, |ui| {
                        ui.set_width((screen.width() - 100.0).clamp(180.0, 600.0));
                        let button_width = ui.available_width();
                        let visuals = ui.visuals_mut();
                        visuals.override_text_color = Some(AMBER);
                        visuals.widgets.inactive.bg_fill = PANEL;
                        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, AMBER);
                        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, BRIGHT);
                        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BRIGHT);
                        visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, BRIGHT);
                        for widget in [
                            &mut visuals.widgets.inactive,
                            &mut visuals.widgets.hovered,
                            &mut visuals.widgets.active,
                            &mut visuals.widgets.noninteractive,
                        ] {
                            widget.corner_radius = egui::CornerRadius::ZERO;
                        }
                        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, MUTED);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("●")
                                    .color(AMBER)
                                    .font(FontId::monospace(14.0)),
                            );
                            ui.label(
                                RichText::new("SYSTEM ONLINE")
                                    .color(AMBER)
                                    .font(FontId::monospace(13.0)),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new("BUILD 0.1")
                                        .color(MUTED)
                                        .font(FontId::monospace(12.0)),
                                );
                            });
                        });
                        ui.add_space(14.0);
                        ui.label(
                            RichText::new("OTTERBOX")
                                .color(BRIGHT)
                                .font(FontId::monospace(42.0))
                                .strong(),
                        );
                        ui.label(
                            RichText::new("PHYSICS SANDBOX  /  TEST ENVIRONMENT")
                                .color(MUTED)
                                .font(FontId::monospace(12.0)),
                        );
                        ui.add_space(14.0);
                        ui.separator();
                        ui.add_space(10.0);

                        match page {
                            MenuPage::Home => {
                                ui.label(
                                    RichText::new("// ГЛАВНОЕ МЕНЮ")
                                        .color(AMBER)
                                        .font(FontId::monospace(14.0)),
                                );
                                ui.add_space(16.0);
                                let play = egui::Button::new(
                                    RichText::new("▶   ИГРАТЬ")
                                        .color(BRIGHT)
                                        .font(FontId::monospace(20.0)),
                                )
                                .fill(Color32::from_rgb(73, 47, 17))
                                .stroke(Stroke::new(1.0_f32, AMBER));
                                if ui.add_sized([button_width, 52.0], play).clicked() {
                                    action = Some(MenuAction::Maps);
                                }
                                ui.add_space(10.0);
                                let exit = egui::Button::new(
                                    RichText::new("ВЫЙТИ")
                                        .color(AMBER)
                                        .font(FontId::monospace(16.0)),
                                )
                                .fill(Color32::from_rgb(28, 20, 12))
                                .stroke(Stroke::new(1.0_f32, MUTED));
                                if ui.add_sized([button_width, 44.0], exit).clicked() {
                                    action = Some(MenuAction::Exit);
                                }
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("ВЫБЕРИ РЕЖИМ И ЗАПУСТИ СИМУЛЯЦИЮ")
                                        .color(MUTED)
                                        .font(FontId::monospace(11.0)),
                                );
                            }
                            MenuPage::Maps => {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("// ВЫБОР КАРТЫ")
                                            .color(AMBER)
                                            .font(FontId::monospace(14.0)),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(format!("{} MAPS", ALL_MAPS.len()))
                                                .color(MUTED)
                                                .font(FontId::monospace(12.0)),
                                        );
                                    });
                                });
                                ui.add_space(10.0);
                                ScrollArea::vertical()
                                    .max_height((screen_height - 380.0).max(80.0))
                                    .show(ui, |ui| {
                                        for (index, &(map, description)) in
                                            ALL_MAPS.iter().enumerate()
                                        {
                                            let active = *selected_map == index;
                                            let fill = if active {
                                                Color32::from_rgb(73, 47, 17)
                                            } else {
                                                Color32::from_rgb(24, 18, 11)
                                            };
                                            let stroke = if active { AMBER } else { MUTED };
                                            let text_color = if active { BRIGHT } else { AMBER };
                                            let label = format!(
                                                "{}  {:<10}\n{}",
                                                if active { ">" } else { " " },
                                                map.to_ascii_uppercase(),
                                                description
                                            );
                                            let response = ui.add_sized(
                                                [ui.available_width(), 48.0],
                                                egui::Button::new(
                                                    RichText::new(label)
                                                        .color(text_color)
                                                        .font(FontId::monospace(12.0)),
                                                )
                                                .wrap()
                                                .fill(fill)
                                                .stroke(Stroke::new(1.0_f32, stroke)),
                                            );
                                            if response.hovered() {
                                                *selected_map = index;
                                            }
                                            if response.clicked() {
                                                action = Some(MenuAction::Start(map.to_string()));
                                            }
                                        }
                                    });
                                ui.add_space(8.0);
                                if ui
                                    .button(
                                        RichText::new("←  НАЗАД")
                                            .color(AMBER)
                                            .font(FontId::monospace(14.0)),
                                    )
                                    .clicked()
                                {
                                    action = Some(MenuAction::Home);
                                }
                            }
                        }
                    });
            });
        });
    action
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
    let mut menu_page = if auto_start_sky {
        None
    } else {
        Some(MenuPage::Home)
    };
    let mut was_idle = true;
    let mut selected_map = ALL_MAPS
        .iter()
        .position(|&(map, _)| map == "arena")
        .unwrap_or(0);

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
        cubemap_resolution: 512,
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

        if !console.open
            && octx
                .just_pressed_keys
                .iter()
                .any(|key| matches!(key, KeyCode::Escape))
        {
            if menu_page == Some(MenuPage::Maps) {
                menu_page = Some(MenuPage::Home);
            } else if menu_page.is_none() {
                session_handle.send(SessionCommand::Disconnect);
                octx.render_config.show_grid = false;
                octx.render_config.sky.enabled = false;
                menu_page = Some(MenuPage::Home);
            }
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
        // Console commands use the same session flow as menu buttons.
        if was_idle && !st.is_idle {
            menu_page = None;
        } else if !was_idle && st.is_idle {
            menu_page = Some(MenuPage::Home);
        }
        was_idle = st.is_idle;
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
            RenderMode::TexelSplatting => {
                format!("SPLAT {}px", octx.render_config.cubemap_resolution)
            }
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

        if let Some(page) = menu_page.filter(|_| !console.open) {
            if let Some(action) = draw_game_menu(
                egui_ctx,
                page,
                &mut selected_map,
                egui_ctx.screen_rect().height(),
            ) {
                match action {
                    MenuAction::Home => menu_page = Some(MenuPage::Home),
                    MenuAction::Maps => menu_page = Some(MenuPage::Maps),
                    MenuAction::Start(map) => {
                        octx.render_config.show_grid = true;
                        octx.render_config.sky.enabled = true;
                        session_handle.send(SessionCommand::StartSoloTest { map });
                        menu_page = None;
                    }
                    MenuAction::Exit => octx.request_exit = true,
                }
            }
        } else if menu_page.is_none() && !console.open {
            egui::Area::new(egui::Id::new("otterbox_return_to_menu"))
                .fixed_pos(egui::pos2(18.0, 18.0))
                .show(egui_ctx, |ui| {
                    if ui
                        .button(egui::RichText::new("MENU  [ESC]").monospace())
                        .clicked()
                    {
                        menu_page = Some(MenuPage::Home);
                        session_handle.send(SessionCommand::Disconnect);
                        octx.render_config.show_grid = false;
                        octx.render_config.sky.enabled = false;
                    }
                });
        }

        let mut env = CommandEnv {
            render_config: Some(octx.render_config),
            draw_colliders: Some(octx.draw_colliders),
            request_exit: &mut octx.request_exit,
            status_tag: &mut status_tag,
        };

        let idle_hint = if st.is_idle && menu_page.is_none() {
            Some("[~]")
        } else {
            None
        };
        draw_console_ui(egui_ctx, &mut console, &telemetry, &mut env, idle_hint);

        octx.capture_input = console.open || menu_page.is_some();
    });

    if let Err(e) = app.run() {
        eprintln!("otterbox exited with error: {e}");
    }
}

#[cfg(test)]
mod menu_tests {
    use super::*;
    use egui::{epaint::Shape, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Vec2};

    fn frame(
        ctx: &egui::Context,
        page: MenuPage,
        size: Vec2,
        events: Vec<Event>,
    ) -> (Option<MenuAction>, egui::FullOutput) {
        let mut action = None;
        let output = ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ctx| action = draw_game_menu(ctx, page, &mut 0, size.y),
        );
        (action, output)
    }

    fn text_rect(shape: &Shape, label: &str) -> Option<Rect> {
        match shape {
            Shape::Text(text) if text.galley.job.text == label => {
                Some(Rect::from_min_size(text.pos, text.galley.size()))
            }
            Shape::Vec(shapes) => shapes.iter().find_map(|shape| text_rect(shape, label)),
            _ => None,
        }
    }

    fn click(page: MenuPage, size: Vec2, label: &str) -> MenuAction {
        let ctx = egui::Context::default();
        frame(&ctx, page, size, vec![]);
        let (_, output) = frame(&ctx, page, size, vec![]);
        let rect = output
            .shapes
            .iter()
            .find_map(|shape| text_rect(&shape.shape, label))
            .unwrap_or_else(|| panic!("Missing menu label: {label}"));
        assert!(Rect::from_min_size(Pos2::ZERO, size).contains_rect(rect));
        let pos = rect.center();
        let pointer = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(
            &ctx,
            page,
            size,
            vec![Event::PointerMoved(pos), pointer(true)],
        );
        frame(&ctx, page, size, vec![pointer(false)])
            .0
            .unwrap_or_else(|| panic!("Menu button did not respond: {label}"))
    }

    #[test]
    fn home_buttons_open_map_picker_and_exit() {
        for size in [egui::vec2(1280.0, 720.0), egui::vec2(640.0, 480.0)] {
            assert_eq!(click(MenuPage::Home, size, "▶   ИГРАТЬ"), MenuAction::Maps);
            assert_eq!(click(MenuPage::Home, size, "ВЫЙТИ"), MenuAction::Exit);
        }
    }

    #[test]
    fn map_picker_starts_map_and_can_go_back_on_small_windows() {
        for size in [egui::vec2(1280.0, 720.0), egui::vec2(640.0, 480.0)] {
            assert_eq!(click(MenuPage::Maps, size, "←  НАЗАД"), MenuAction::Home);
            let (map, description) = ALL_MAPS[0];
            let label = format!(">  {:<10}\n{description}", map.to_ascii_uppercase());
            assert_eq!(
                click(MenuPage::Maps, size, &label),
                MenuAction::Start(map.to_string())
            );
        }
    }
}

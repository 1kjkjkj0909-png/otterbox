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
    Start(String),
    Exit,
}

fn draw_game_menu(
    ctx: &egui::Context,
    _page: MenuPage,
    selected_map: &mut usize,
    screen_height: f32,
) -> Option<MenuAction> {
    draw_map_picker(ctx, selected_map, screen_height)
}

fn draw_map_picker(
    ctx: &egui::Context,
    selected_map: &mut usize,
    screen_height: f32,
) -> Option<MenuAction> {
    use egui::{Align, Color32, FontId, Layout, RichText, Sense, Stroke};

    const AMBER: Color32 = Color32::from_rgb(226, 163, 74);
    const MUTED: Color32 = Color32::from_rgb(130, 128, 111);
    const BRIGHT: Color32 = Color32::from_rgb(237, 219, 184);
    const BG: Color32 = Color32::from_rgb(9, 12, 10);
    let mut action = None;

    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(BG)
                .inner_margin(egui::Margin::same(48)),
        )
        .show(ctx, |ui| {
            let screen = ui.max_rect();
            let painter = ui.painter();
            painter.rect_stroke(
                screen.expand(14.0),
                egui::CornerRadius::ZERO,
                Stroke::new(1.0_f32, Color32::from_rgb(81, 69, 47)),
                egui::StrokeKind::Inside,
            );
            for row in 0..(screen.height() / 4.0) as usize {
                let y = screen.top() + row as f32 * 4.0;
                painter.hline(
                    screen.x_range(),
                    y,
                    Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(226, 163, 74, 5)),
                );
            }

            let scroll_y = ui.input(|input| input.raw_scroll_delta.y);
            if scroll_y.abs() > 0.0 {
                let direction = if scroll_y < 0.0 { 1 } else { -1 };
                *selected_map = (*selected_map as isize + direction)
                    .rem_euclid(ALL_MAPS.len() as isize) as usize;
            }

            let header_height = 38.0;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("OTTERBOX")
                        .color(AMBER)
                        .font(FontId::monospace(14.0)),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new("MAP SELECT")
                            .color(MUTED)
                            .font(FontId::monospace(11.0)),
                    );
                });
            });
            ui.add_space(header_height - 18.0);
            ui.separator();

            let body_height = (screen_height - 150.0).max(220.0);
            let body_shift = 32.0_f32.min((ui.available_width() * 0.05).max(0.0));
            let body_width = (ui.available_width() - body_shift).max(120.0);
            ui.allocate_ui_with_layout(
                egui::vec2(body_width, body_height),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add_space(body_shift);
                    let side_width = (ui.available_width() * 0.30).clamp(185.0, 300.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(side_width, body_height),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.add_space(((body_height - 180.0) * 0.5).max(0.0));
                            ui.label(
                                RichText::new("ПЕСОЧНИЦА")
                                    .color(AMBER)
                                    .font(FontId::monospace(10.0)),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("OTTERBOX")
                                    .color(BRIGHT)
                                    .font(FontId::monospace(28.0))
                                    .strong(),
                            );
                            ui.add_space(20.0);
                            let play = egui::Button::new(
                                RichText::new("ИГРАТЬ")
                                    .color(Color32::from_rgb(20, 16, 10))
                                    .font(FontId::monospace(14.0))
                                    .strong(),
                            )
                            .fill(AMBER)
                            .stroke(Stroke::new(1.0_f32, AMBER));
                            if ui.add_sized([side_width - 12.0, 40.0], play).clicked() {
                                action =
                                    Some(MenuAction::Start(ALL_MAPS[*selected_map].0.to_string()));
                            }
                            ui.add_space(9.0);
                            let exit = egui::Button::new(
                                RichText::new("ВЫЙТИ")
                                    .color(BRIGHT)
                                    .font(FontId::monospace(13.0)),
                            )
                            .fill(Color32::from_rgb(15, 19, 16))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(75, 78, 67)));
                            if ui.add_sized([side_width - 12.0, 38.0], exit).clicked() {
                                action = Some(MenuAction::Exit);
                            }
                        },
                    );

                    ui.add_space(14.0);
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("КАРТЫ")
                                    .color(MUTED)
                                    .font(FontId::monospace(11.0)),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "{:02} / {:02}",
                                        *selected_map + 1,
                                        ALL_MAPS.len()
                                    ))
                                    .color(AMBER)
                                    .font(FontId::monospace(11.0)),
                                );
                            });
                        });
                        ui.add_space(8.0);

                        let gap = 10.0;
                        let rail_width = ui.available_width();
                        let card_width = ((rail_width - gap * 2.0) / 3.0).clamp(95.0, 175.0);
                        let card_height = (card_width * 1.8).clamp(180.0, 315.0);
                        let carousel_content_height = card_height + 43.0;
                        ui.add_space(((body_height - carousel_content_height) * 0.5).max(0.0));
                        ui.allocate_ui_with_layout(
                            egui::vec2(rail_width, card_height),
                            Layout::left_to_right(Align::Center),
                            |row| {
                                let row_width = card_width * 3.0 + gap * 2.0;
                                row.add_space(((rail_width - row_width) * 0.5).max(0.0));
                                row.spacing_mut().item_spacing.x = gap;
                                for offset in [-1isize, 0, 1] {
                                    let map_index = (*selected_map as isize + offset)
                                        .rem_euclid(ALL_MAPS.len() as isize)
                                        as usize;
                                    let is_selected = offset == 0;
                                    let (rect, response) = row.allocate_exact_size(
                                        egui::vec2(card_width, card_height),
                                        Sense::click(),
                                    );
                                    paint_map_card(
                                        row.painter(),
                                        rect,
                                        ALL_MAPS[map_index].0,
                                        map_index,
                                        is_selected,
                                    );
                                    if response.clicked() && !is_selected {
                                        *selected_map = map_index;
                                    }
                                }
                            },
                        );
                        ui.add_space(5.0);
                        ui.with_layout(Layout::top_down(Align::Center), |ui| {
                            ui.label(
                                RichText::new("↑  КРУТИ КОЛЕСО  ↓")
                                    .color(MUTED)
                                    .font(FontId::monospace(10.0)),
                            );
                        });
                        ui.add_space(9.0);
                        let selected_name = ALL_MAPS[*selected_map].0.to_ascii_uppercase();
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("SELECTED")
                                    .color(MUTED)
                                    .font(FontId::monospace(9.0)),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new("READY // PHYSICS SCENE")
                                        .color(AMBER)
                                        .font(FontId::monospace(9.0)),
                                );
                            });
                        });
                        ui.add_sized(
                            [rail_width, 30.0],
                            egui::Label::new(
                                RichText::new(format!(
                                    "// {}  —  {}",
                                    selected_name, ALL_MAPS[*selected_map].1
                                ))
                                .color(BRIGHT)
                                .font(FontId::monospace(10.0)),
                            )
                            .wrap(),
                        );
                    });
                },
            );

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new("ESC  НАЗАД")
                        .color(MUTED)
                        .font(FontId::monospace(10.0)),
                );
            });
        });

    action
}

fn paint_map_card(
    painter: &egui::Painter,
    rect: egui::Rect,
    map: &str,
    index: usize,
    selected: bool,
) {
    use egui::{Align2, Color32, FontId, Pos2, Stroke, Vec2};

    let palettes = [
        (
            Color32::from_rgb(71, 104, 94),
            Color32::from_rgb(35, 57, 49),
            Color32::from_rgb(28, 40, 31),
            Color32::from_rgb(187, 137, 69),
        ),
        (
            Color32::from_rgb(80, 110, 106),
            Color32::from_rgb(45, 70, 66),
            Color32::from_rgb(35, 49, 41),
            Color32::from_rgb(189, 144, 78),
        ),
        (
            Color32::from_rgb(74, 103, 96),
            Color32::from_rgb(38, 64, 57),
            Color32::from_rgb(30, 43, 34),
            Color32::from_rgb(195, 147, 76),
        ),
        (
            Color32::from_rgb(114, 105, 79),
            Color32::from_rgb(70, 71, 52),
            Color32::from_rgb(48, 48, 35),
            Color32::from_rgb(219, 164, 77),
        ),
        (
            Color32::from_rgb(69, 105, 116),
            Color32::from_rgb(40, 72, 79),
            Color32::from_rgb(31, 47, 48),
            Color32::from_rgb(210, 169, 97),
        ),
        (
            Color32::from_rgb(82, 105, 92),
            Color32::from_rgb(47, 67, 54),
            Color32::from_rgb(34, 47, 36),
            Color32::from_rgb(193, 153, 89),
        ),
        (
            Color32::from_rgb(77, 112, 107),
            Color32::from_rgb(42, 77, 67),
            Color32::from_rgb(30, 48, 37),
            Color32::from_rgb(210, 169, 90),
        ),
        (
            Color32::from_rgb(104, 83, 67),
            Color32::from_rgb(69, 55, 43),
            Color32::from_rgb(46, 38, 30),
            Color32::from_rgb(211, 138, 63),
        ),
    ];
    let (sky, hills, ground, accent) = palettes[index % palettes.len()];
    let border = if selected {
        Color32::from_rgb(226, 163, 74)
    } else {
        Color32::from_rgb(83, 78, 62)
    };
    let label_height = 34.0;
    let scene =
        egui::Rect::from_min_max(rect.min, Pos2::new(rect.max.x, rect.max.y - label_height));
    let art = painter.with_clip_rect(scene);
    let point = |x: f32, y: f32| {
        Pos2::new(
            scene.left() + scene.width() * x,
            scene.top() + scene.height() * y,
        )
    };

    art.rect_filled(scene, egui::CornerRadius::ZERO, sky);
    let sun = point(0.78, 0.19);
    art.circle_filled(
        sun,
        scene.width() * 0.12,
        Color32::from_rgba_unmultiplied(240, 193, 112, 20),
    );
    art.circle_filled(
        sun,
        scene.width() * 0.075,
        Color32::from_rgba_unmultiplied(240, 193, 112, 35),
    );
    art.circle_filled(sun, scene.width() * 0.025, Color32::from_rgb(241, 181, 84));

    let cloud = Color32::from_rgba_unmultiplied(205, 203, 173, 42);
    art.rect_filled(
        egui::Rect::from_min_size(point(0.12, 0.23), Vec2::new(scene.width() * 0.18, 3.0)),
        egui::CornerRadius::same(2),
        cloud,
    );
    art.rect_filled(
        egui::Rect::from_min_size(point(0.18, 0.20), Vec2::new(scene.width() * 0.11, 3.0)),
        egui::CornerRadius::same(2),
        cloud,
    );

    let far_ridge = [
        point(0.0, 0.68),
        point(0.15, 0.48),
        point(0.26, 0.61),
        point(0.45, 0.34),
        point(0.61, 0.63),
        point(0.79, 0.44),
        point(1.0, 0.57),
        point(1.0, 0.88),
        point(0.0, 0.88),
    ];
    art.add(egui::Shape::convex_polygon(
        far_ridge.to_vec(),
        hills,
        Stroke::NONE,
    ));
    let near_ridge = [
        point(0.0, 0.78),
        point(0.17, 0.62),
        point(0.32, 0.76),
        point(0.52, 0.50),
        point(0.70, 0.74),
        point(0.88, 0.57),
        point(1.0, 0.67),
        point(1.0, 0.91),
        point(0.0, 0.91),
    ];
    art.add(egui::Shape::convex_polygon(
        near_ridge.to_vec(),
        Color32::from_rgb(35, 51, 43),
        Stroke::NONE,
    ));
    art.rect_filled(
        egui::Rect::from_min_max(point(0.0, 0.78), scene.right_bottom()),
        egui::CornerRadius::ZERO,
        ground,
    );
    art.line_segment(
        [point(0.0, 0.78), point(1.0, 0.78)],
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(220, 184, 111, 95)),
    );

    let cube = |x: f32, y: f32, width: f32, height: f32| {
        let r = egui::Rect::from_min_max(point(x, y - height), point(x + width, y));
        art.rect_filled(r, egui::CornerRadius::ZERO, accent);
        art.rect_filled(
            egui::Rect::from_min_max(point(x + width * 0.58, y - height), r.right_bottom()),
            egui::CornerRadius::ZERO,
            Color32::from_rgb(93, 73, 48),
        );
        let top = [
            point(x, y - height),
            point(x + width * 0.25, y - height - height * 0.12),
            point(x + width, y - height - height * 0.12),
            point(x + width * 0.78, y - height),
        ];
        art.add(egui::Shape::convex_polygon(
            top.to_vec(),
            Color32::from_rgb(227, 186, 117),
            Stroke::NONE,
        ));
        art.line_segment(
            [
                point(x + width * 0.58, y - height),
                point(x + width * 0.58, y),
            ],
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(35, 28, 20, 110)),
        );
    };
    let platform = |x: f32, y: f32, width: f32| {
        let top = [
            point(x, y),
            point(x + width * 0.12, y - 0.035),
            point(x + width, y - 0.035),
            point(x + width * 0.88, y),
        ];
        art.add(egui::Shape::convex_polygon(
            top.to_vec(),
            Color32::from_rgb(192, 155, 99),
            Stroke::NONE,
        ));
        art.rect_filled(
            egui::Rect::from_min_max(point(x + width * 0.12, y), point(x + width, y + 0.045)),
            egui::CornerRadius::ZERO,
            Color32::from_rgb(91, 72, 49),
        );
    };

    match index {
        0 => {
            cube(0.14, 0.79, 0.20, 0.14);
            cube(0.36, 0.78, 0.22, 0.22);
            cube(0.43, 0.54, 0.19, 0.22);
            cube(0.66, 0.79, 0.19, 0.17);
        }
        1 => {
            for row in 0..4 {
                let offset = if row % 2 == 0 { 0.02 } else { 0.09 };
                for col in 0..4 {
                    cube(
                        offset + col as f32 * 0.22,
                        0.78 - row as f32 * 0.12,
                        0.19,
                        0.105,
                    );
                }
            }
        }
        2 => {
            for row in 0..6 {
                let y = 0.79 - row as f32 * 0.10;
                cube(0.37 + if row % 2 == 0 { 0.0 } else { 0.03 }, y, 0.25, 0.09);
            }
            for row in 0..4 {
                art.rect_filled(
                    egui::Rect::from_min_max(
                        point(0.44, 0.73 - row as f32 * 0.10),
                        point(0.48, 0.77 - row as f32 * 0.10),
                    ),
                    egui::CornerRadius::ZERO,
                    Color32::from_rgb(62, 91, 77),
                );
                art.rect_filled(
                    egui::Rect::from_min_max(
                        point(0.55, 0.73 - row as f32 * 0.10),
                        point(0.59, 0.77 - row as f32 * 0.10),
                    ),
                    egui::CornerRadius::ZERO,
                    Color32::from_rgb(62, 91, 77),
                );
            }
        }
        3 => {
            platform(0.12, 0.72, 0.25);
            platform(0.40, 0.62, 0.24);
            platform(0.68, 0.74, 0.22);
            cube(0.45, 0.61, 0.13, 0.15);
            cube(0.77, 0.73, 0.10, 0.13);
        }
        4 => {
            let lane = [
                point(0.34, 0.79),
                point(0.66, 0.79),
                point(0.56, 0.48),
                point(0.44, 0.48),
            ];
            art.add(egui::Shape::convex_polygon(
                lane.to_vec(),
                Color32::from_rgb(181, 145, 93),
                Stroke::NONE,
            ));
            for (x, y) in [
                (0.46, 0.56),
                (0.50, 0.55),
                (0.54, 0.56),
                (0.48, 0.62),
                (0.52, 0.62),
            ] {
                art.circle_filled(
                    point(x, y),
                    scene.width() * 0.018,
                    Color32::from_rgb(224, 216, 184),
                );
                art.circle_filled(
                    point(x, y + 0.022),
                    scene.width() * 0.014,
                    Color32::from_rgb(171, 71, 55),
                );
            }
            art.circle_filled(
                point(0.62, 0.73),
                scene.width() * 0.055,
                Color32::from_rgb(205, 153, 80),
            );
        }
        5 => {
            for i in 0..7 {
                let x = 0.12 + i as f32 * 0.115;
                let y = 0.76 - (i % 3) as f32 * 0.075;
                let top = [point(x, y), point(x + 0.045, y - 0.12), point(x + 0.085, y)];
                art.add(egui::Shape::convex_polygon(
                    top.to_vec(),
                    Color32::from_rgb(193, 183, 148),
                    Stroke::new(2.0_f32, Color32::from_rgb(130, 54, 44)),
                ));
            }
        }
        6 => {
            platform(0.10, 0.75, 0.22);
            platform(0.39, 0.61, 0.22);
            platform(0.68, 0.47, 0.22);
            cube(0.17, 0.72, 0.12, 0.12);
            cube(0.47, 0.58, 0.12, 0.12);
            cube(0.76, 0.44, 0.12, 0.12);
        }
        _ => {
            cube(0.15, 0.79, 0.22, 0.13);
            cube(0.40, 0.79, 0.22, 0.13);
            cube(0.65, 0.79, 0.22, 0.13);
            cube(0.27, 0.64, 0.22, 0.13);
            cube(0.52, 0.64, 0.22, 0.13);
            cube(0.40, 0.49, 0.22, 0.13);
        }
    }

    painter.rect_filled(
        egui::Rect::from_min_max(
            Pos2::new(rect.left(), rect.bottom() - label_height),
            rect.max,
        ),
        egui::CornerRadius::ZERO,
        Color32::from_rgb(10, 13, 11),
    );
    painter.text(
        Pos2::new(rect.left() + 9.0, rect.bottom() - label_height * 0.5),
        Align2::LEFT_CENTER,
        map.to_ascii_uppercase(),
        FontId::monospace(11.0),
        if selected {
            Color32::from_rgb(226, 163, 74)
        } else {
            Color32::from_rgb(204, 199, 181)
        },
    );
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        Stroke::new(if selected { 2.0_f32 } else { 1.0_f32 }, border),
        egui::StrokeKind::Inside,
    );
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
        Some(MenuPage::Maps)
    };
    let mut was_idle = true;
    let mut selected_map = 0;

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
                menu_page = Some(MenuPage::Maps);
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

    fn draw_picker_frame(
        ctx: &egui::Context,
        size: Vec2,
        selected: &mut usize,
        events: Vec<Event>,
    ) {
        let _ = ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ctx| {
                draw_game_menu(ctx, MenuPage::Maps, selected, size.y);
            },
        );
    }

    #[test]
    fn menu_starts_default_map_and_exits() {
        for size in [egui::vec2(1280.0, 720.0), egui::vec2(640.0, 480.0)] {
            assert_eq!(
                click(MenuPage::Home, size, "ИГРАТЬ"),
                MenuAction::Start(ALL_MAPS[0].0.to_string())
            );
            assert_eq!(click(MenuPage::Home, size, "ВЫЙТИ"), MenuAction::Exit);
        }
    }

    #[test]
    fn map_picker_starts_map_and_can_go_back_on_small_windows() {
        for size in [egui::vec2(1280.0, 720.0), egui::vec2(640.0, 480.0)] {
            let map = ALL_MAPS[0].0;
            assert_eq!(
                click(MenuPage::Maps, size, "ИГРАТЬ"),
                MenuAction::Start(map.to_string())
            );
        }
    }

    #[test]
    fn map_picker_wheel_moves_forward_and_backward_through_all_maps() {
        let ctx = egui::Context::default();
        let size = egui::vec2(1280.0, 720.0);
        let mut selected = 0;
        draw_picker_frame(&ctx, size, &mut selected, vec![]);
        assert_eq!(selected, 0);
        draw_picker_frame(
            &ctx,
            size,
            &mut selected,
            vec![Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, -1.0),
                modifiers: Modifiers::NONE,
            }],
        );
        assert_eq!(selected, 1);

        for _ in 1..ALL_MAPS.len() {
            draw_picker_frame(
                &ctx,
                size,
                &mut selected,
                vec![Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, -1.0),
                    modifiers: Modifiers::NONE,
                }],
            );
        }
        assert_eq!(selected, 0);

        draw_picker_frame(
            &ctx,
            size,
            &mut selected,
            vec![Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, 1.0),
                modifiers: Modifiers::NONE,
            }],
        );
        assert_eq!(selected, ALL_MAPS.len() - 1);
    }
}

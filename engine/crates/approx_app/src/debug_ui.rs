#[cfg(feature = "debug-ui")]
use approx_render::{LightingMode, PalettePreset, RenderConfig, RenderMode, RenderStats, SkyConfig, SkyPreset};

/// Optional resource written by game/network code inside `ApproxWorld` to publish live
/// multiplayer telemetry into `EngineTelemetry` (for the inspector or `approx_console`).
#[derive(Debug, Clone, Copy, Default)]
pub struct NetTelemetry {
    pub active: bool,
    pub rtt_ms: u64,
    pub rollbacks: u64,
}

/// Frame & simulation telemetry displayed in the debug UI.
#[derive(Debug, Clone, Copy, Default)]
pub struct EngineTelemetry {
    pub fps: f32,
    pub frame_ms: f32,
    pub tick: u64,
    pub tick_ms: f32,
    pub threaded_sim: bool,
    pub rtt_ms: Option<u64>,
    pub rollbacks: Option<u64>,
}

#[cfg(feature = "debug-ui")]
pub type DebugUiCallback = Box<dyn FnMut(&mut egui::Ui)>;

#[cfg(feature = "debug-ui")]
pub fn draw_inspector_ui(
    ctx: &egui::Context,
    config: &mut RenderConfig,
    stats: RenderStats,
    telemetry: EngineTelemetry,
    draw_colliders: &mut bool,
    extra_ui: &mut Option<DebugUiCallback>,
) {
    egui::Window::new("approximate :: Inspector")
        .default_pos(egui::pos2(12.0, 12.0))
        .default_width(290.0)
        .show(ctx, |ui| {
            ui.label(format!(
                "FPS: {:.1} ({:.2} ms) | Tick: {} ({:.2} ms)",
                telemetry.fps, telemetry.frame_ms, telemetry.tick, telemetry.tick_ms
            ));
            ui.label(format!(
                "Mode: {} | Sim: {} | Instances: {} | Cube Faces: {}",
                match config.mode {
                    RenderMode::TexelSplatting => "Texel Splatting",
                    RenderMode::StandardForward => "Standard Forward",
                },
                if telemetry.threaded_sim {
                    "Threaded"
                } else {
                    "Sync"
                },
                stats.instances_drawn,
                stats.visible_cubemap_faces
            ));

            if let Some(rtt) = telemetry.rtt_ms {
                ui.label(format!(
                    "Net RTT: {} ms | Rollbacks: {}",
                    rtt,
                    telemetry.rollbacks.unwrap_or(0)
                ));
            }

            ui.separator();
            ui.heading("Renderer");
            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut config.mode,
                    RenderMode::TexelSplatting,
                    "Texel Splatting",
                );
                ui.selectable_value(
                    &mut config.mode,
                    RenderMode::StandardForward,
                    "Standard Forward",
                );
            });

            if config.mode == RenderMode::TexelSplatting {
                ui.horizontal(|ui| {
                    ui.label("Cubemap Res:");
                    for res in [96u32, 128, 192, 256, 384, 512] {
                        ui.selectable_value(&mut config.cubemap_resolution, res, format!("{res}"));
                    }
                });
                ui.add(
                    egui::Slider::new(&mut config.grid_snap_size, 0.0..=2.0)
                        .text("Grid Snap (m)"),
                );
                ui.add(
                    egui::Slider::new(&mut config.splat_scale, 0.9..=1.5).text("Splat Scale"),
                );
            }

            ui.separator();
            ui.heading("Lighting & Sky");
            ui.horizontal(|ui| {
                ui.selectable_value(&mut config.lighting_mode, LightingMode::Flat, "Flat");
                ui.selectable_value(&mut config.lighting_mode, LightingMode::Cel, "Cel");
                ui.selectable_value(
                    &mut config.lighting_mode,
                    LightingMode::QuantizedPbr,
                    "Quant PBR",
                );
            });
            ui.add(egui::Slider::new(&mut config.shading_bands, 1..=12).text("Shading Bands"));
            ui.horizontal(|ui| {
                ui.checkbox(&mut config.shadows_enabled, "Shadows");
                ui.checkbox(&mut config.oklab_posterize, "OKLab");
                ui.checkbox(&mut config.sky.enabled, "Sky Dome");
            });
            ui.add(egui::Slider::new(&mut config.bloom_intensity, 0.0..=1.0).text("HDR Bloom"));
            ui.horizontal_wrapped(|ui| {
                ui.label("Sky:");
                for &(name, preset, _) in &SkyPreset::ALL {
                    if ui.small_button(name).clicked() {
                        config.sky = SkyConfig::preset(preset);
                    }
                }
            });

            ui.checkbox(&mut config.outline_enabled, "Depth + Normal Outlines");
            if config.outline_enabled {
                ui.add(
                    egui::Slider::new(&mut config.outline_depth_threshold, 0.02..=0.5)
                        .text("Depth Thresh"),
                );
                ui.add(
                    egui::Slider::new(&mut config.outline_normal_threshold, 0.1..=1.5)
                        .text("Normal Thresh"),
                );
            }

            egui::ComboBox::from_label("Palette")
                .selected_text(config.palette.name())
                .show_ui(ui, |ui| {
                    for preset in PalettePreset::ALL {
                        ui.selectable_value(&mut config.palette, preset, preset.name());
                    }
                });

            ui.add(
                egui::Slider::new(&mut config.dithering_strength, 0.0..=0.25)
                    .text("Bayer Dither"),
            );

            ui.separator();
            ui.horizontal(|ui| {
                ui.checkbox(&mut config.show_grid, "World Grid");
                ui.checkbox(&mut config.show_debug_lines, "Debug Lines");
                ui.checkbox(draw_colliders, "Colliders");
            });

            if let Some(custom) = extra_ui.as_mut() {
                ui.separator();
                custom(ui);
            }

            ui.separator();
            ui.small("Controls: Hold RMB + Mouse to look, WASD + Space/Ctrl to fly, Shift = boost");
        });
}

use crate::command::{CommandEnv, Console, FpsHudMode, LogLevel};
use crate::theme::ConsoleTheme;
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Frame, Key, Layout, Margin, Pos2, Rect,
    RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Vec2,
};

/// Minimalist telemetry snapshot passed to the console header, sparklines & persistent FPS HUD.
#[derive(Debug, Clone, Default)]
pub struct ConsoleTelemetry {
    pub fps: f32,
    pub frame_ms: f32,
    pub tick: u64,
    pub tick_ms: f32,
    pub instances: u32,
    pub cube_faces: u32,
    pub render_summary: String,
    pub net_summary: Option<String>,
}

/// Draws the standalone retro amber terminal UI when `console.open == true`,
/// plus the persistent corner FPS HUD (`fps on/full`) when enabled!
pub fn draw_console_ui(
    ctx: &egui::Context,
    console: &mut Console,
    telemetry: &ConsoleTelemetry,
    env: &mut CommandEnv<'_>,
    idle_hint: Option<&str>,
) {
    console.push_telemetry(telemetry.fps, telemetry.tick_ms);
    let theme = console.theme.clone();

    // Persistent retro FPS HUD (drawn in top-right even when console is closed!)
    if !console.open && console.fps_hud != FpsHudMode::Off {
        draw_fps_hud(ctx, &theme, console.fps_hud, telemetry);
    }

    if !console.open {
        if let Some(hint) = idle_hint {
            draw_idle_hint(ctx, &theme, hint);
        }
        return;
    }

    let screen = ctx.screen_rect();
    let margin = 10.0;
    let height = if theme.fullscreen {
        (screen.height() - margin * 2.0).max(200.0)
    } else {
        ((screen.height() - margin * 2.0) * theme.height_fraction)
            .clamp(260.0, screen.height() - margin * 2.0)
    };
    let panel_rect = Rect::from_min_size(
        Pos2::new(screen.left() + margin, screen.top() + margin),
        Vec2::new((screen.width() - margin * 2.0).max(320.0), height),
    );

    let mono = FontId::monospace(theme.font_size);
    let mono_small = FontId::monospace((theme.font_size - 1.5).max(10.0));

    let mut pending_execute: Option<String> = None;

    // Reset suggestion selection index whenever input text changes
    if console.input_buf != console.last_input_for_sel {
        console.selected_suggestion = 0;
        console.last_input_for_sel = console.input_buf.clone();
    }

    let completion = console.complete(&console.input_buf);
    if !completion.items.is_empty() {
        console.selected_suggestion = console
            .selected_suggestion
            .min(completion.items.len() - 1);
    } else {
        console.selected_suggestion = 0;
    }

    egui::Area::new(egui::Id::new("approx_console_area"))
        .fixed_pos(panel_rect.min)
        .order(egui::Order::Foreground)
        .interactable(true)
        .show(ctx, |ui| {
            ui.set_min_size(panel_rect.size());
            ui.set_max_size(panel_rect.size());

            let visuals = ui.visuals_mut();
            visuals.override_text_color = Some(theme.primary);
            visuals.extreme_bg_color = theme.bg;
            visuals.selection.bg_fill = theme.selection_bg;
            visuals.selection.stroke = Stroke::new(1.0_f32, theme.selection_fg);
            visuals.widgets.noninteractive.corner_radius = CornerRadius::ZERO;
            visuals.widgets.inactive.corner_radius = CornerRadius::ZERO;
            visuals.widgets.hovered.corner_radius = CornerRadius::ZERO;
            visuals.widgets.active.corner_radius = CornerRadius::ZERO;

            Frame::NONE
                .fill(theme.bg)
                .stroke(Stroke::new(theme.border_width, theme.primary))
                .corner_radius(CornerRadius::ZERO)
                .inner_margin(Margin::same(0))
                .show(ui, |ui| {
                    ui.set_min_size(panel_rect.size());
                    ui.set_max_size(panel_rect.size());

                    // 1) Top header bar
                    Frame::NONE
                        .fill(theme.panel_bg)
                        .stroke(Stroke::new(theme.border_width, theme.primary))
                        .inner_margin(Margin::symmetric(10, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(" {} ", console.title))
                                        .font(mono.clone())
                                        .color(theme.selection_fg)
                                        .background_color(theme.selection_bg)
                                        .strong(),
                                );
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(format!("[{}]", env.status_tag))
                                        .font(mono.clone())
                                        .color(theme.bright),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "FPS {:5.1} | TICK {:>6} | OBJ {}",
                                            telemetry.fps, telemetry.tick, telemetry.instances,
                                        ))
                                        .font(mono_small.clone())
                                        .color(theme.primary),
                                    );
                                });
                            });
                        });

                    // 2) Optional Sparkline Telemetry Strip (toggle via `stats`)
                    if theme.show_telemetry_strip {
                        ui.add_space(4.0);
                        Frame::NONE
                            .inner_margin(Margin::symmetric(8, 2))
                            .show(ui, |ui| {
                                let fps_peak = console
                                    .fps_samples
                                    .iter()
                                    .copied()
                                    .fold(60.0_f32, f32::max)
                                    * 1.2;
                                let tick_peak = console
                                    .tick_ms_samples
                                    .iter()
                                    .copied()
                                    .fold(1.0_f32, f32::max)
                                    * 1.25;
                                ui.columns(2, |cols| {
                                    draw_sparkline_box(
                                        &mut cols[0],
                                        &theme,
                                        "FPS",
                                        &console.fps_samples,
                                        fps_peak,
                                        true,
                                        &mono_small,
                                    );
                                    draw_sparkline_box(
                                        &mut cols[1],
                                        &theme,
                                        "TICK (ms)",
                                        &console.tick_ms_samples,
                                        tick_peak,
                                        false,
                                        &mono_small,
                                    );
                                });
                            });
                    }

                    // 3) Main scrollable output log
                    let sugg_height = if completion.items.is_empty() {
                        0.0
                    } else {
                        (completion.items.len() as f32) * (theme.font_size + 4.5) + 12.0
                    };
                    let usage_height = if completion.active_usage.is_some() {
                        theme.font_size + 8.0
                    } else {
                        0.0
                    };
                    let bottom_reserved = 40.0 + sugg_height + usage_height;
                    let log_height = (ui.available_height() - bottom_reserved).max(60.0);

                    Frame::NONE
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ScrollArea::vertical()
                                .id_salt("approx_console_scroll")
                                .max_height(log_height)
                                .min_scrolled_height(log_height)
                                .auto_shrink([false, false])
                                .stick_to_bottom(true)
                                .show(ui, |ui| {
                                    for line in console.logs() {
                                        let color = match line.level {
                                            LogLevel::Plain => theme.primary,
                                            LogLevel::Banner => theme.bright,
                                            LogLevel::Command => theme.bright,
                                            LogLevel::Info => theme.primary,
                                            LogLevel::Ok => theme.ok,
                                            LogLevel::Warn => theme.warn,
                                            LogLevel::Error => theme.error,
                                        };
                                        ui.label(
                                            RichText::new(&line.text)
                                                .font(mono.clone())
                                                .color(color),
                                        );
                                    }
                                    if console.scroll_to_bottom {
                                        ui.scroll_to_cursor(Some(Align::BOTTOM));
                                    }
                                });
                        });
                    console.scroll_to_bottom = false;

                    // 4) Input prompt row (fixed stable egui::Id so focus is NEVER lost!)
                    let input_id = egui::Id::new("approx_console_cmd_input");
                    Frame::NONE
                        .fill(theme.panel_bg)
                        .stroke(Stroke::new(theme.border_width, theme.primary))
                        .inner_margin(Margin::symmetric(10, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(">")
                                        .font(mono.clone())
                                        .color(theme.bright)
                                        .strong(),
                                );

                                let tab_pressed =
                                    ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Tab));
                                let up_pressed = ui.input_mut(|i| {
                                    i.consume_key(egui::Modifiers::NONE, Key::ArrowUp)
                                });
                                let down_pressed = ui.input_mut(|i| {
                                    i.consume_key(egui::Modifiers::NONE, Key::ArrowDown)
                                });
                                let esc_pressed = ui.input_mut(|i| {
                                    i.consume_key(egui::Modifiers::NONE, Key::Escape)
                                });

                                if esc_pressed {
                                    console.open = false;
                                }

                                let has_suggs = !completion.items.is_empty();
                                if tab_pressed && has_suggs {
                                    if let Some(chosen) =
                                        completion.items.get(console.selected_suggestion)
                                    {
                                        console.apply_completion(completion.replace_from, chosen);
                                    }
                                }

                                if up_pressed {
                                    if has_suggs && !console.input_buf.is_empty() {
                                        if console.selected_suggestion == 0 {
                                            console.selected_suggestion = completion.items.len() - 1;
                                        } else {
                                            console.selected_suggestion -= 1;
                                        }
                                    } else {
                                        console.history_prev();
                                        console.focus_input_next_frame = true;
                                    }
                                }
                                if down_pressed {
                                    if has_suggs && !console.input_buf.is_empty() {
                                        console.selected_suggestion =
                                            (console.selected_suggestion + 1)
                                                % completion.items.len();
                                    } else {
                                        console.history_next();
                                        console.focus_input_next_frame = true;
                                    }
                                }

                                let output = TextEdit::singleline(&mut console.input_buf)
                                    .id(input_id)
                                    .font(mono.clone())
                                    .text_color(theme.bright)
                                    .frame(false)
                                    .desired_width(ui.available_width())
                                    .show(ui);
                                let resp = output.response;

                                if console.focus_input_next_frame {
                                    resp.request_focus();
                                    let mut state = output.state;
                                    let end =
                                        egui::text::CCursor::new(console.input_buf.chars().count());
                                    state
                                        .cursor
                                        .set_char_range(Some(egui::text::CCursorRange::one(end)));
                                    state.store(ui.ctx(), input_id);
                                    console.focus_input_next_frame = false;
                                } else if console.open && !resp.has_focus() {
                                    resp.request_focus();
                                }

                                // Strip accidental backquote/tilde/ё typed when toggling
                                if console.input_buf.ends_with('`')
                                    || console.input_buf.ends_with('~')
                                    || console.input_buf.ends_with('ё')
                                    || console.input_buf.ends_with('Ё')
                                {
                                    console.input_buf.pop();
                                }

                                let enter_pressed = (resp.lost_focus() || resp.has_focus())
                                    && ui.input(|i| i.key_pressed(Key::Enter));
                                if enter_pressed && !console.input_buf.trim().is_empty() {
                                    let line = std::mem::take(&mut console.input_buf);
                                    pending_execute = Some(line);
                                    console.focus_input_next_frame = true;
                                }
                            });
                        });

                    // 5) Active command signature hint (1 clean line)
                    if let Some(usage) = &completion.active_usage {
                        Frame::NONE
                            .fill(theme.panel_bg)
                            .inner_margin(Margin::symmetric(10, 2))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(format!("SYNTAX: {usage}"))
                                        .font(mono_small.clone())
                                        .color(theme.dim),
                                );
                            });
                    }

                    // 6) GRiD Compass-style inverted autocomplete list (supports BOTH commands & args!)
                    if !completion.items.is_empty() {
                        let sel = console
                            .selected_suggestion
                            .min(completion.items.len() - 1);
                        let mut clicked_idx: Option<usize> = None;
                        Frame::NONE
                            .fill(theme.panel_bg)
                            .stroke(Stroke::new(theme.border_width, theme.dim))
                            .inner_margin(Margin::symmetric(10, 3))
                            .show(ui, |ui| {
                                for (i, item) in completion.items.iter().enumerate() {
                                    let is_sel = i == sel;
                                    let row_text =
                                        format!(" {:<24} {}", item.label, item.description);
                                    let rt = if is_sel {
                                        RichText::new(row_text)
                                            .font(mono_small.clone())
                                            .color(theme.selection_fg)
                                            .background_color(theme.selection_bg)
                                    } else {
                                        RichText::new(row_text)
                                            .font(mono_small.clone())
                                            .color(theme.primary)
                                    };
                                    if ui
                                        .add(egui::Label::new(rt).sense(Sense::click()))
                                        .clicked()
                                    {
                                        clicked_idx = Some(i);
                                    }
                                }
                            });
                        if let Some(idx) = clicked_idx {
                            if let Some(chosen) = completion.items.get(idx) {
                                console.apply_completion(completion.replace_from, chosen);
                            }
                        }
                    }

                    // 7) Subtle CRT scanline overlay across console rect
                    if theme.scanlines && theme.scanline_alpha > 0 {
                        let painter = ui.painter();
                        let scan_col =
                            Color32::from_rgba_unmultiplied(0, 0, 0, theme.scanline_alpha);
                        let mut y = panel_rect.top();
                        while y < panel_rect.bottom() {
                            painter.line_segment(
                                [
                                    Pos2::new(panel_rect.left(), y),
                                    Pos2::new(panel_rect.right(), y),
                                ],
                                Stroke::new(1.0_f32, scan_col),
                            );
                            y += 3.0;
                        }
                    }
                });
        });

    if let Some(line) = pending_execute {
        console.execute(&line, env);
    }
}

/// Persistent retro corner FPS / telemetry HUD drawn when `fps on` or `fps full` is active.
pub fn draw_fps_hud(
    ctx: &egui::Context,
    theme: &ConsoleTheme,
    mode: FpsHudMode,
    telemetry: &ConsoleTelemetry,
) {
    let mono = FontId::monospace(12.5);
    egui::Area::new(egui::Id::new("approx_console_fps_hud"))
        .anchor(Align2::RIGHT_TOP, Vec2::new(-12.0, 12.0))
        .interactable(false)
        .show(ctx, |ui| {
            Frame::NONE
                .fill(theme.bg)
                .stroke(Stroke::new(theme.border_width, theme.primary))
                .corner_radius(CornerRadius::ZERO)
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| match mode {
                    FpsHudMode::Off => {}
                    FpsHudMode::Compact => {
                        ui.label(
                            RichText::new(format!(
                                "FPS {:5.1} | {:4.1}ms",
                                telemetry.fps, telemetry.frame_ms
                            ))
                            .font(mono.clone())
                            .color(theme.bright),
                        );
                    }
                    FpsHudMode::Full => {
                        ui.label(
                            RichText::new(format!(
                                "FPS {:5.1} ({:4.1}ms) | TICK {:>6} ({:.2}ms)",
                                telemetry.fps, telemetry.frame_ms, telemetry.tick, telemetry.tick_ms
                            ))
                            .font(mono.clone())
                            .color(theme.bright),
                        );
                        ui.label(
                            RichText::new(format!(
                                "{} | OBJ {} | FACES {}",
                                telemetry.render_summary, telemetry.instances, telemetry.cube_faces
                            ))
                            .font(mono.clone())
                            .color(theme.primary),
                        );
                        if let Some(net) = &telemetry.net_summary {
                            ui.label(
                                RichText::new(format!("NET {net}"))
                                    .font(mono.clone())
                                    .color(theme.ok),
                            );
                        }
                    }
                });
        });
}

fn draw_sparkline_box(
    ui: &mut egui::Ui,
    theme: &ConsoleTheme,
    title: &str,
    samples: &std::collections::VecDeque<f32>,
    max_val: f32,
    filled_bars: bool,
    font: &FontId,
) {
    let width = ui.available_width().max(120.0);
    let height = 56.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let painter = ui.painter();

    painter.rect_filled(rect, CornerRadius::ZERO, theme.panel_bg);
    painter.rect_stroke(
        rect,
        CornerRadius::ZERO,
        Stroke::new(theme.border_width, theme.dim),
        StrokeKind::Inside,
    );

    let latest = samples.back().copied().unwrap_or(0.0);
    painter.text(
        Pos2::new(rect.left() + 6.0, rect.top() + 3.0),
        Align2::LEFT_TOP,
        format!("{title} [{latest:.1}]"),
        font.clone(),
        theme.primary,
    );

    let plot = Rect::from_min_max(
        Pos2::new(rect.left() + 6.0, rect.top() + 18.0),
        Pos2::new(rect.right() - 6.0, rect.bottom() - 5.0),
    );
    let n = samples.len().max(1);
    let step_x = plot.width() / n as f32;

    if filled_bars {
        for (i, &val) in samples.iter().enumerate() {
            let norm = (val / max_val).clamp(0.0, 1.0);
            let h = plot.height() * norm;
            let bar = Rect::from_min_max(
                Pos2::new(plot.left() + i as f32 * step_x, plot.bottom() - h),
                Pos2::new(plot.left() + (i + 1) as f32 * step_x - 1.0, plot.bottom()),
            );
            let col = if norm > 0.75 {
                theme.bright
            } else {
                theme.primary
            };
            painter.rect_filled(bar, CornerRadius::ZERO, col);
        }
    } else {
        let mut prev: Option<Pos2> = None;
        for (i, &val) in samples.iter().enumerate() {
            let norm = (val / max_val).clamp(0.0, 1.0);
            let pt = Pos2::new(
                plot.left() + (i as f32 + 0.5) * step_x,
                plot.bottom() - plot.height() * norm,
            );
            if let Some(p0) = prev {
                painter.line_segment([p0, pt], Stroke::new(1.5_f32, theme.primary));
            }
            painter.rect_filled(
                Rect::from_center_size(pt, Vec2::splat(2.5)),
                CornerRadius::ZERO,
                theme.bright,
            );
            prev = Some(pt);
        }
    }
}

pub fn draw_idle_hint(ctx: &egui::Context, theme: &ConsoleTheme, text: &str) {
    let mono = FontId::monospace(13.0);
    egui::Area::new(egui::Id::new("approx_console_idle_hint"))
        .fixed_pos(Pos2::new(14.0, 14.0))
        .interactable(false)
        .show(ctx, |ui| {
            Frame::NONE
                .fill(theme.bg)
                .stroke(Stroke::new(theme.border_width, theme.dim))
                .corner_radius(CornerRadius::ZERO)
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.label(RichText::new(text).font(mono).color(theme.primary));
                });
        });
}

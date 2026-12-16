use crate::theme::ConsoleTheme;
#[cfg(feature = "render-commands")]
use approx_render::{LightingMode, PalettePreset, RenderConfig, RenderMode, SkyConfig, SkyPreset};
use std::collections::{BTreeMap, VecDeque};

/// Severity/style tag for a single terminal output line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Plain,
    Banner,
    Command,
    Info,
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub struct LogLine {
    pub level: LogLevel,
    pub text: String,
}

/// Persistent corner FPS HUD display mode (visible even when the console is closed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FpsHudMode {
    #[default]
    Off,
    Compact,
    Full,
}

/// Single autocomplete suggestion for either a command name or a command argument.
#[derive(Debug, Clone)]
pub struct CompletionItem {
    /// Text inserted at the current token position.
    pub insert_text: String,
    /// Display label in the autocomplete list.
    pub label: String,
    /// Short explanation of this command or argument value.
    pub description: String,
    /// Whether to append a trailing space after inserting (e.g. for subcommands expecting a value).
    pub trailing_space: bool,
}

impl CompletionItem {
    pub fn arg(value: impl Into<String>, description: impl Into<String>) -> Self {
        let v = value.into();
        Self {
            label: v.clone(),
            insert_text: v,
            description: description.into(),
            trailing_space: false,
        }
    }

    pub fn subcmd(
        value: impl Into<String>,
        label: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            insert_text: value.into(),
            label: label.into(),
            description: description.into(),
            trailing_space: true,
        }
    }
}

/// Result of querying autocomplete for the current input line.
#[derive(Debug, Clone, Default)]
pub struct CompletionState {
    /// Signature hint for the currently typed command (if recognized).
    pub active_usage: Option<String>,
    /// Byte offset inside `input` where the token being completed begins.
    pub replace_from: usize,
    /// Candidate completions for the current token.
    pub items: Vec<CompletionItem>,
}

/// Dynamic argument completer receiving the already-parsed argument tokens before the current word
/// (`prev_args`) and the current partial prefix (`current_prefix`).
pub type ArgCompleter = Box<dyn Fn(&[&str], &str) -> Vec<CompletionItem> + Send>;

/// Optional engine/host hooks passed into command handlers on execution.
pub struct CommandEnv<'a> {
    #[cfg(feature = "render-commands")]
    pub render_config: Option<&'a mut RenderConfig>,
    pub draw_colliders: Option<&'a mut bool>,
    pub request_exit: &'a mut bool,
    pub status_tag: &'a mut String,
}

#[derive(Debug, Clone)]
pub struct CommandMeta {
    pub name: String,
    pub usage: String,
    pub description: String,
}

/// Execution context handed to every registered console command.
pub struct CommandContext<'a, 'e> {
    pub theme: &'a mut ConsoleTheme,
    pub fps_hud: &'a mut FpsHudMode,
    pub env: &'a mut CommandEnv<'e>,
    logs: &'a mut Vec<LogLine>,
    history: &'a [String],
    command_list: Vec<CommandMeta>,
    should_clear: &'a mut bool,
}

impl<'a, 'e> CommandContext<'a, 'e> {
    pub fn print(&mut self, msg: impl Into<String>) {
        self.logs.push(LogLine {
            level: LogLevel::Plain,
            text: msg.into(),
        });
    }

    pub fn info(&mut self, msg: impl Into<String>) {
        self.logs.push(LogLine {
            level: LogLevel::Info,
            text: msg.into(),
        });
    }

    pub fn ok(&mut self, msg: impl Into<String>) {
        self.logs.push(LogLine {
            level: LogLevel::Ok,
            text: msg.into(),
        });
    }

    pub fn warn(&mut self, msg: impl Into<String>) {
        self.logs.push(LogLine {
            level: LogLevel::Warn,
            text: msg.into(),
        });
    }

    pub fn err(&mut self, msg: impl Into<String>) {
        self.logs.push(LogLine {
            level: LogLevel::Error,
            text: msg.into(),
        });
    }

    pub fn clear(&mut self) {
        *self.should_clear = true;
    }

    pub fn history(&self) -> &[String] {
        self.history
    }

    pub fn commands(&self) -> &[CommandMeta] {
        &self.command_list
    }
}

pub type CommandHandler = Box<dyn FnMut(&[&str], &mut CommandContext<'_, '_>) + Send>;

struct RegisteredCommand {
    meta: CommandMeta,
    completer: Option<ArgCompleter>,
    handler: CommandHandler,
}

/// Standalone, reusable retro developer/game console with hierarchical argument autocomplete
/// and a persistent retro FPS HUD.
pub struct Console {
    pub title: String,
    pub open: bool,
    pub theme: ConsoleTheme,
    pub fps_hud: FpsHudMode,
    pub status_tag: String,
    pub input_buf: String,
    logs: Vec<LogLine>,
    max_logs: usize,
    history: Vec<String>,
    history_cursor: Option<usize>,
    commands: BTreeMap<String, RegisteredCommand>,
    pub(crate) fps_samples: VecDeque<f32>,
    pub(crate) tick_ms_samples: VecDeque<f32>,
    pub(crate) focus_input_next_frame: bool,
    pub(crate) scroll_to_bottom: bool,
    pub(crate) selected_suggestion: usize,
    pub(crate) last_input_for_sel: String,
}

impl Console {
    pub fn new(title: impl Into<String>) -> Self {
        let mut console = Self {
            title: title.into(),
            open: false,
            theme: ConsoleTheme::amber(),
            fps_hud: FpsHudMode::Off,
            status_tag: "IDLE".to_string(),
            input_buf: String::new(),
            logs: Vec::with_capacity(256),
            max_logs: 500,
            history: Vec::new(),
            history_cursor: None,
            commands: BTreeMap::new(),
            fps_samples: VecDeque::from(vec![0.0; 48]),
            tick_ms_samples: VecDeque::from(vec![0.0; 48]),
            focus_input_next_frame: false,
            scroll_to_bottom: false,
            selected_suggestion: 0,
            last_input_for_sel: String::new(),
        };
        console.register_builtin_commands();
        #[cfg(feature = "render-commands")]
        console.register_render_commands();
        console
    }

    pub fn with_theme(mut self, theme: ConsoleTheme) -> Self {
        self.theme = theme;
        self
    }

    pub fn with_open(mut self, open: bool) -> Self {
        self.open = open;
        self.focus_input_next_frame = open;
        self
    }

    pub fn with_fps_hud(mut self, mode: FpsHudMode) -> Self {
        self.fps_hud = mode;
        self
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.focus_input_next_frame = true;
            self.scroll_to_bottom = true;
        }
    }

    pub fn push_banner(&mut self, ascii_art: &str) {
        for line in ascii_art.lines() {
            self.push_log(LogLevel::Banner, line.to_string());
        }
    }

    pub fn push_log(&mut self, level: LogLevel, text: impl Into<String>) {
        self.logs.push(LogLine {
            level,
            text: text.into(),
        });
        if self.logs.len() > self.max_logs {
            let overflow = self.logs.len() - self.max_logs;
            self.logs.drain(0..overflow);
        }
        self.scroll_to_bottom = true;
    }

    pub fn logs(&self) -> &[LogLine] {
        &self.logs
    }

    pub fn push_telemetry(&mut self, fps: f32, tick_ms: f32) {
        if self.fps_samples.len() >= 48 {
            self.fps_samples.pop_front();
        }
        self.fps_samples.push_back(fps);

        if self.tick_ms_samples.len() >= 48 {
            self.tick_ms_samples.pop_front();
        }
        self.tick_ms_samples.push_back(tick_ms);
    }

    /// Registers a command without custom argument completion.
    pub fn register<F>(
        &mut self,
        name: impl Into<String>,
        usage: impl Into<String>,
        description: impl Into<String>,
        handler: F,
    ) where
        F: FnMut(&[&str], &mut CommandContext<'_, '_>) + Send + 'static,
    {
        let key = name.into().to_ascii_lowercase();
        let meta = CommandMeta {
            name: key.clone(),
            usage: usage.into(),
            description: description.into(),
        };
        self.commands.insert(
            key,
            RegisteredCommand {
                meta,
                completer: None,
                handler: Box::new(handler),
            },
        );
    }

    /// Registers a command WITH hierarchical argument autocomplete.
    pub fn register_with_completer<C, F>(
        &mut self,
        name: impl Into<String>,
        usage: impl Into<String>,
        description: impl Into<String>,
        completer: C,
        handler: F,
    ) where
        C: Fn(&[&str], &str) -> Vec<CompletionItem> + Send + 'static,
        F: FnMut(&[&str], &mut CommandContext<'_, '_>) + Send + 'static,
    {
        let key = name.into().to_ascii_lowercase();
        let meta = CommandMeta {
            name: key.clone(),
            usage: usage.into(),
            description: description.into(),
        };
        self.commands.insert(
            key,
            RegisteredCommand {
                meta,
                completer: Some(Box::new(completer)),
                handler: Box::new(handler),
            },
        );
    }

    /// Computes context-aware completions for BOTH command names AND nested arguments!
    pub fn complete(&self, input: &str) -> CompletionState {
        let trimmed_start = input.trim_start();
        if trimmed_start.is_empty() {
            return CompletionState::default();
        }

        let leading_ws = input.len() - trimmed_start.len();
        let ends_with_space = input.chars().last().is_some_and(|c| c.is_whitespace());

        // Split into tokens with byte offsets
        let mut parts: Vec<(usize, &str)> = Vec::new();
        let mut cur_start: Option<usize> = None;
        for (i, ch) in input.char_indices() {
            if ch.is_whitespace() {
                if let Some(st) = cur_start.take() {
                    parts.push((st, &input[st..i]));
                }
            } else if cur_start.is_none() {
                cur_start = Some(i);
            }
        }
        if let Some(st) = cur_start {
            parts.push((st, &input[st..]));
        }

        if parts.is_empty() {
            return CompletionState::default();
        }

        // Case 1: Completing the command name (first token, no trailing space yet)
        if parts.len() == 1 && !ends_with_space {
            let prefix = parts[0].1.to_ascii_lowercase();
            let items: Vec<CompletionItem> = self
                .commands
                .values()
                .filter(|c| c.meta.name.starts_with(&prefix))
                .take(8)
                .map(|c| CompletionItem {
                    insert_text: c.meta.name.clone(),
                    label: c.meta.usage.clone(),
                    description: c.meta.description.clone(),
                    trailing_space: c.completer.is_some() || c.meta.usage.contains(' '),
                })
                .collect();

            let active_usage = self.commands.get(&prefix).map(|c| c.meta.usage.clone());
            return CompletionState {
                active_usage,
                replace_from: leading_ws,
                items,
            };
        }

        // Case 2: Completing arguments of a recognized command!
        let cmd_key = parts[0].1.to_ascii_lowercase();
        let Some(reg) = self.commands.get(&cmd_key) else {
            return CompletionState::default();
        };

        let (prev_args, cur_prefix, replace_from): (Vec<&str>, &str, usize) = if ends_with_space {
            let prev = parts[1..].iter().map(|&(_, s)| s).collect();
            (prev, "", input.len())
        } else {
            let last = parts.last().unwrap();
            let prev = parts[1..parts.len() - 1].iter().map(|&(_, s)| s).collect();
            (prev, last.1, last.0)
        };

        let mut items = if let Some(completer) = &reg.completer {
            completer(&prev_args, cur_prefix)
        } else {
            Vec::new()
        };
        items.truncate(18);

        CompletionState {
            active_usage: Some(reg.meta.usage.clone()),
            replace_from,
            items,
        }
    }

    /// Applies a chosen `CompletionItem` into `self.input_buf`.
    pub fn apply_completion(&mut self, replace_from: usize, item: &CompletionItem) {
        let clamped = replace_from.min(self.input_buf.len());
        self.input_buf.truncate(clamped);
        self.input_buf.push_str(&item.insert_text);
        if item.trailing_space {
            self.input_buf.push(' ');
        }
        self.selected_suggestion = 0;
        self.focus_input_next_frame = true;
    }

    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let next = match self.history_cursor {
            None => self.history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_cursor = Some(next);
        self.input_buf = self.history[next].clone();
    }

    pub fn history_next(&mut self) {
        if self.history.is_empty() {
            return;
        }
        match self.history_cursor {
            None => {}
            Some(i) if i + 1 >= self.history.len() => {
                self.history_cursor = None;
                self.input_buf.clear();
            }
            Some(i) => {
                self.history_cursor = Some(i + 1);
                self.input_buf = self.history[i + 1].clone();
            }
        }
    }

    pub fn execute(&mut self, raw_line: &str, env: &mut CommandEnv<'_>) {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            return;
        }

        self.push_log(LogLevel::Command, format!("> {trimmed}"));
        if self.history.last().map(|s| s.as_str()) != Some(trimmed) {
            self.history.push(trimmed.to_string());
        }
        self.history_cursor = None;
        self.selected_suggestion = 0;

        let tokens = tokenize_args(trimmed);
        if tokens.is_empty() {
            return;
        }
        let cmd_name = tokens[0].to_ascii_lowercase();
        let arg_refs: Vec<&str> = tokens[1..].iter().map(String::as_str).collect();

        let command_list: Vec<CommandMeta> =
            self.commands.values().map(|c| c.meta.clone()).collect();

        let Some(mut reg) = self.commands.remove(&cmd_name) else {
            self.push_log(
                LogLevel::Error,
                format!("ERR  Unknown command `{cmd_name}`. Type `help`."),
            );
            return;
        };

        let mut should_clear = false;
        {
            let mut ctx = CommandContext {
                theme: &mut self.theme,
                fps_hud: &mut self.fps_hud,
                env,
                logs: &mut self.logs,
                history: &self.history,
                command_list,
                should_clear: &mut should_clear,
            };
            (reg.handler)(&arg_refs, &mut ctx);
        }
        self.commands.insert(cmd_name, reg);
        self.status_tag = env.status_tag.clone();

        if should_clear {
            self.logs.clear();
        }
        self.scroll_to_bottom = true;
    }

    fn register_builtin_commands(&mut self) {
        self.register(
            "help",
            "help [command]",
            "List all registered commands or inspect one",
            |args, ctx| {
                if let Some(&target) = args.first() {
                    let key = target.to_ascii_lowercase();
                    if let Some(meta) = ctx.commands().iter().find(|c| c.name == key) {
                        let usage = meta.usage.clone();
                        let desc = meta.description.clone();
                        ctx.ok(format!("USAGE : {usage}"));
                        ctx.print(format!("INFO  : {desc}"));
                    } else {
                        ctx.err(format!("Unknown command `{target}`"));
                    }
                    return;
                }
                ctx.info("---- REGISTERED COMMANDS ----");
                let metas = ctx.commands().to_vec();
                for m in metas {
                    ctx.print(format!("{:<26} {}", m.usage, m.description));
                }
            },
        );

        self.register("clear", "clear", "Clear console output", |_args, ctx| {
            ctx.clear();
        });

        self.register("echo", "echo <text>", "Print text to console", |args, ctx| {
            ctx.print(args.join(" "));
        });

        self.register("history", "history", "Show command history", |_args, ctx| {
            let items: Vec<String> = ctx.history().to_vec();
            for (i, line) in items.iter().enumerate() {
                ctx.print(format!("{:>3}  {line}", i + 1));
            }
        });

        // `fps` / `hud` — persistent corner FPS HUD visible even when console is closed!
        for cmd in ["fps", "hud"] {
            self.register_with_completer(
                cmd,
                format!("{cmd} [on|full|off]"),
                "Toggle persistent corner FPS / telemetry HUD",
                |prev, prefix| {
                    if !prev.is_empty() {
                        return Vec::new();
                    }
                    filter_items(
                        prefix,
                        &[
                            ("on", "Compact FPS + frame ms HUD"),
                            ("full", "Extended FPS + Tick + Render + Net HUD"),
                            ("off", "Hide FPS HUD"),
                        ],
                        false,
                    )
                },
                |args, ctx| {
                    match args.first().copied() {
                        Some("on" | "1" | "compact") => *ctx.fps_hud = FpsHudMode::Compact,
                        Some("full" | "2" | "all") => *ctx.fps_hud = FpsHudMode::Full,
                        Some("off" | "0") => *ctx.fps_hud = FpsHudMode::Off,
                        _ => {
                            *ctx.fps_hud = match *ctx.fps_hud {
                                FpsHudMode::Off => FpsHudMode::Compact,
                                FpsHudMode::Compact => FpsHudMode::Full,
                                FpsHudMode::Full => FpsHudMode::Off,
                            };
                        }
                    }
                    let label = match *ctx.fps_hud {
                        FpsHudMode::Off => "OFF",
                        FpsHudMode::Compact => "ON (COMPACT)",
                        FpsHudMode::Full => "FULL",
                    };
                    ctx.ok(format!("FPS HUD -> {label}"));
                },
            );
        }

        self.register_with_completer(
            "theme",
            "theme <amber|green|cyan|mono|rgb r g b>",
            "Customize console CRT color theme",
            |prev, prefix| {
                if !prev.is_empty() {
                    return Vec::new();
                }
                filter_items(
                    prefix,
                    &[
                        ("amber", "Default warm amber/orange CRT phosphor"),
                        ("green", "Classic P1 phosphor green"),
                        ("cyan", "Cool ICE cyan"),
                        ("mono", "Crisp monochrome white"),
                        ("rgb", "Custom RGB color: theme rgb <r> <g> <b>"),
                    ],
                    false,
                )
            },
            |args, ctx| match args {
                ["amber"] => {
                    *ctx.theme = ConsoleTheme::amber();
                    ctx.ok("THEME -> AMBER");
                }
                ["green"] => {
                    *ctx.theme = ConsoleTheme::green();
                    ctx.ok("THEME -> GREEN");
                }
                ["cyan"] => {
                    *ctx.theme = ConsoleTheme::cyan();
                    ctx.ok("THEME -> CYAN");
                }
                ["mono"] | ["white"] => {
                    *ctx.theme = ConsoleTheme::mono();
                    ctx.ok("THEME -> MONO");
                }
                ["rgb", r, g, b] => {
                    if let (Ok(r), Ok(g), Ok(b)) =
                        (r.parse::<u8>(), g.parse::<u8>(), b.parse::<u8>())
                    {
                        *ctx.theme = ConsoleTheme::from_rgb(r, g, b);
                        ctx.ok(format!("THEME -> RGB({r}, {g}, {b})"));
                    } else {
                        ctx.err("Expected 0..255 integers: theme rgb 255 140 30");
                    }
                }
                _ => ctx.info("Usage: theme <amber|green|cyan|mono|rgb r g b>"),
            },
        );

        for (name, desc) in [
            ("scanlines", "Toggle CRT scanline overlay"),
            ("stats", "Toggle in-console FPS/tick sparklines"),
            ("fullscreen", "Toggle fullscreen console"),
        ] {
            self.register_with_completer(
                name,
                format!("{name} [on|off]"),
                desc,
                |prev, prefix| {
                    if !prev.is_empty() {
                        return Vec::new();
                    }
                    filter_items(prefix, &[("on", "Enable"), ("off", "Disable")], false)
                },
                move |args, ctx| {
                    let next = match args.first().copied() {
                        Some("on" | "1") => Some(true),
                        Some("off" | "0") => Some(false),
                        _ => None,
                    };
                    match name {
                        "scanlines" => {
                            ctx.theme.scanlines = next.unwrap_or(!ctx.theme.scanlines);
                            let v = ctx.theme.scanlines;
                            ctx.ok(format!("SCANLINES -> {}", if v { "ON" } else { "OFF" }));
                        }
                        "stats" => {
                            ctx.theme.show_telemetry_strip =
                                next.unwrap_or(!ctx.theme.show_telemetry_strip);
                            let v = ctx.theme.show_telemetry_strip;
                            ctx.ok(format!("STATS -> {}", if v { "ON" } else { "OFF" }));
                        }
                        _ => {
                            ctx.theme.fullscreen = next.unwrap_or(!ctx.theme.fullscreen);
                            let v = ctx.theme.fullscreen;
                            ctx.ok(format!("FULLSCREEN -> {}", if v { "ON" } else { "OFF" }));
                        }
                    }
                },
            );
        }

        for cmd in ["quit", "exit"] {
            self.register(cmd, cmd, "Exit application", |_args, ctx| {
                *ctx.env.request_exit = true;
                ctx.ok("SHUTDOWN...");
            });
        }
    }

    #[cfg(feature = "render-commands")]
    fn register_render_commands(&mut self) {
        self.register_with_completer(
            "render",
            "render <subcmd> [value]",
            "Control Texel Splatting, shading, outlines, palette & grid live",
            complete_render_args,
            |args, ctx| {
                let Some(rc) = ctx.env.render_config.as_deref_mut() else {
                    ctx.err("Renderer config not attached.");
                    return;
                };

                match args {
                    [] | ["info"] => {
                        let lines = [
                            "---- RENDER CONFIGURATION ----".to_string(),
                            format!("mode           : {:?}", rc.mode),
                            format!("res            : {} px", rc.cubemap_resolution),
                            format!("snap           : {:.2} m", rc.grid_snap_size),
                            format!("scale          : {:.2}", rc.splat_scale),
                            format!("surface        : {}", rc.surface_align_splats),
                            format!(
                                "light / bands  : {:?} / {} (oklab={}, shadows={}, bloom={:.2})",
                                rc.lighting_mode,
                                rc.shading_bands,
                                rc.oklab_posterize,
                                rc.shadows_enabled,
                                rc.bloom_intensity
                            ),
                            format!(
                                "outline        : {} (depth={:.2}, normal={:.2})",
                                rc.outline_enabled,
                                rc.outline_depth_threshold,
                                rc.outline_normal_threshold
                            ),
                            format!("palette        : {}", rc.palette.name()),
                            format!("dither         : {:.3}", rc.dithering_strength),
                            format!("grid           : {}", rc.show_grid),
                        ];
                        for l in lines {
                            ctx.print(l);
                        }
                    }
                    ["mode", "splat" | "texel"] => {
                        rc.mode = RenderMode::TexelSplatting;
                        ctx.ok("RENDER MODE -> TEXEL SPLATTING");
                    }
                    ["mode", "forward" | "std"] => {
                        rc.mode = RenderMode::StandardForward;
                        ctx.ok("RENDER MODE -> STANDARD FORWARD");
                    }
                    ["res", v] => match v.parse::<u32>() {
                        Ok(res) => {
                            rc.cubemap_resolution = res.clamp(64, 512);
                            let applied = rc.cubemap_resolution;
                            ctx.ok(format!("CUBEMAP RES -> {applied}px"));
                        }
                        Err(_) => ctx.err("Usage: render res <64..512>"),
                    },
                    ["snap", v] => match v.parse::<f32>() {
                        Ok(s) => {
                            rc.grid_snap_size = s.clamp(0.0, 4.0);
                            let applied = rc.grid_snap_size;
                            ctx.ok(format!("GRID SNAP -> {applied:.2}m"));
                        }
                        Err(_) => ctx.err("Usage: render snap <0.0..4.0>"),
                    },
                    ["scale", v] => match v.parse::<f32>() {
                        Ok(s) => {
                            rc.splat_scale = s.clamp(0.8, 2.2);
                            let applied = rc.splat_scale;
                            ctx.ok(format!("SPLAT SCALE -> {applied:.2}"));
                        }
                        Err(_) => ctx.err("Usage: render scale <0.8..2.2>"),
                    },
                    ["surface", v] => {
                        rc.surface_align_splats = matches!(*v, "on" | "1" | "true");
                        let applied = rc.surface_align_splats;
                        ctx.ok(format!("SURFACE ALIGN -> {applied}"));
                    }
                    ["light", m] => match m.to_ascii_lowercase().as_str() {
                        "flat" => {
                            rc.lighting_mode = LightingMode::Flat;
                            ctx.ok("LIGHTING -> FLAT");
                        }
                        "cel" => {
                            rc.lighting_mode = LightingMode::Cel;
                            ctx.ok("LIGHTING -> CEL");
                        }
                        "pbr" => {
                            rc.lighting_mode = LightingMode::QuantizedPbr;
                            ctx.ok("LIGHTING -> QUANTIZED PBR");
                        }
                        _ => ctx.err("Usage: render light <flat|cel|pbr>"),
                    },
                    ["bands", v] => match v.parse::<u32>() {
                        Ok(b) => {
                            rc.shading_bands = b.clamp(1, 16);
                            let applied = rc.shading_bands;
                            ctx.ok(format!("SHADING BANDS -> {applied}"));
                        }
                        Err(_) => ctx.err("Usage: render bands <1..16>"),
                    },
                    ["shadows", v] => {
                        rc.shadows_enabled = matches!(*v, "on" | "1" | "true");
                        let applied = rc.shadows_enabled;
                        ctx.ok(format!("SUN SHADOWS -> {applied}"));
                    }
                    ["oklab", v] => {
                        rc.oklab_posterize = matches!(*v, "on" | "1" | "true");
                        let applied = rc.oklab_posterize;
                        ctx.ok(format!("OKLAB POSTERIZE -> {applied}"));
                    }
                    ["bloom", v] => match v.parse::<f32>() {
                        Ok(b) => {
                            rc.bloom_intensity = b.clamp(0.0, 1.5);
                            let applied = rc.bloom_intensity;
                            ctx.ok(format!("HDR BLOOM -> {applied:.2}"));
                        }
                        Err(_) => ctx.err("Usage: render bloom <0.0..1.5>"),
                    },
                    ["outline", v] => {
                        rc.outline_enabled = matches!(*v, "on" | "1" | "true");
                        let applied = rc.outline_enabled;
                        ctx.ok(format!("OUTLINES -> {applied}"));
                    }
                    ["outline_depth", v] => match v.parse::<f32>() {
                        Ok(d) => {
                            rc.outline_depth_threshold = d.clamp(0.02, 1.0);
                            let applied = rc.outline_depth_threshold;
                            ctx.ok(format!("OUTLINE DEPTH THRESH -> {applied:.2}"));
                        }
                        Err(_) => ctx.err("Usage: render outline_depth <0.02..1.0>"),
                    },
                    ["outline_normal", v] => match v.parse::<f32>() {
                        Ok(n) => {
                            rc.outline_normal_threshold = n.clamp(0.1, 1.5);
                            let applied = rc.outline_normal_threshold;
                            ctx.ok(format!("OUTLINE NORMAL THRESH -> {applied:.2}"));
                        }
                        Err(_) => ctx.err("Usage: render outline_normal <0.1..1.5>"),
                    },
                    ["palette", p] => match p.to_ascii_lowercase().as_str() {
                        "none" | "off" => {
                            rc.palette = PalettePreset::None;
                            ctx.ok("PALETTE -> NONE");
                        }
                        "pico8" => {
                            rc.palette = PalettePreset::Pico8;
                            ctx.ok("PALETTE -> PICO-8");
                        }
                        "gameboy" | "gb" => {
                            rc.palette = PalettePreset::GameBoy;
                            ctx.ok("PALETTE -> GAMEBOY");
                        }
                        "sweetie16" => {
                            rc.palette = PalettePreset::Sweetie16;
                            ctx.ok("PALETTE -> SWEETIE 16");
                        }
                        "endesga16" => {
                            rc.palette = PalettePreset::Endesga16;
                            ctx.ok("PALETTE -> ENDESGA 16");
                        }
                        _ => ctx.err("Palettes: none | pico8 | gameboy | sweetie16 | endesga16"),
                    },
                    ["dither", v] => match v.parse::<f32>() {
                        Ok(d) => {
                            rc.dithering_strength = d.clamp(0.0, 0.35);
                            let applied = rc.dithering_strength;
                            ctx.ok(format!("BAYER DITHER -> {applied:.3}"));
                        }
                        Err(_) => ctx.err("Usage: render dither <0.0..0.35>"),
                    },
                    ["grid", v] => {
                        rc.show_grid = matches!(*v, "on" | "1" | "true");
                        let applied = rc.show_grid;
                        ctx.ok(format!("WORLD GRID -> {applied}"));
                    }
                    ["colliders", v] => {
                        let on = matches!(*v, "on" | "1" | "true");
                        rc.show_debug_lines = on;
                        if let Some(dc) = ctx.env.draw_colliders.as_deref_mut() {
                            *dc = on;
                        }
                        ctx.ok(format!("COLLIDERS -> {on}"));
                    }
                    _ => ctx.info("Type `render ` and press TAB to browse all render subcommands."),
                }
            },
        );

        // `sky` — full procedural sky dome & atmospheric sky-light control
        self.register_with_completer(
            "sky",
            "sky <day|sunset|dusk|night|overcast|amber|sun|intensity|fog|on|off|info>",
            "Control procedural sky dome, sun angle, sky-light irradiance & fog",
            complete_sky_args,
            |args, ctx| {
                let Some(rc) = ctx.env.render_config.as_deref_mut() else {
                    ctx.err("Renderer config not attached.");
                    return;
                };
                match args {
                    [] | ["info"] => {
                        let s = &rc.sky;
                        let lines = [
                            "---- SKY & SUN LIGHTING ----".to_string(),
                            format!("enabled        : {}", s.enabled),
                            format!(
                                "sun angle      : elev={:.1}°  azim={:.1}°  intensity={:.2}",
                                s.sun_elevation_deg, s.sun_azimuth_deg, s.sun_intensity
                            ),
                            format!("sky light      : {:.2}", s.sky_light_intensity),
                            format!("fog density    : {:.2}", s.fog_density),
                            format!("shadows        : {}", rc.shadows_enabled),
                        ];
                        for l in lines {
                            ctx.print(l);
                        }
                    }
                    ["on"] => {
                        rc.sky.enabled = true;
                        ctx.ok("SKY -> ON");
                    }
                    ["off"] => {
                        rc.sky.enabled = false;
                        ctx.ok("SKY -> OFF");
                    }
                    ["day"] => {
                        rc.sky = SkyConfig::preset(SkyPreset::Day);
                        ctx.ok("SKY -> DAY");
                    }
                    ["sunset"] => {
                        rc.sky = SkyConfig::preset(SkyPreset::Sunset);
                        ctx.ok("SKY -> SUNSET");
                    }
                    ["dusk"] => {
                        rc.sky = SkyConfig::preset(SkyPreset::Dusk);
                        ctx.ok("SKY -> DUSK");
                    }
                    ["night"] => {
                        rc.sky = SkyConfig::preset(SkyPreset::Night);
                        ctx.ok("SKY -> NIGHT");
                    }
                    ["overcast"] => {
                        rc.sky = SkyConfig::preset(SkyPreset::Overcast);
                        ctx.ok("SKY -> OVERCAST");
                    }
                    ["amber"] => {
                        rc.sky = SkyConfig::preset(SkyPreset::Amber);
                        ctx.ok("SKY -> AMBER");
                    }
                    ["sun", elev] => match elev.parse::<f32>() {
                        Ok(e) => {
                            rc.sky.enabled = true;
                            rc.sky.sun_elevation_deg = e.clamp(-15.0, 89.0);
                            let ev = rc.sky.sun_elevation_deg;
                            ctx.ok(format!("SUN ELEVATION -> {ev:.1}°"));
                        }
                        Err(_) => ctx.err("Usage: sky sun <elev_deg> [azim_deg]"),
                    },
                    ["sun", elev, azim] => match (elev.parse::<f32>(), azim.parse::<f32>()) {
                        (Ok(e), Ok(a)) => {
                            rc.sky.enabled = true;
                            rc.sky.sun_elevation_deg = e.clamp(-15.0, 89.0);
                            rc.sky.sun_azimuth_deg = a;
                            let ev = rc.sky.sun_elevation_deg;
                            let az = rc.sky.sun_azimuth_deg;
                            ctx.ok(format!("SUN -> elev={ev:.1}° azim={az:.1}°"));
                        }
                        _ => ctx.err("Usage: sky sun <elev_deg> <azim_deg>"),
                    },
                    ["intensity", v] => match v.parse::<f32>() {
                        Ok(val) => {
                            rc.sky.sky_light_intensity = val.clamp(0.0, 2.5);
                            let applied = rc.sky.sky_light_intensity;
                            ctx.ok(format!("SKY LIGHT INTENSITY -> {applied:.2}"));
                        }
                        Err(_) => ctx.err("Usage: sky intensity <0.0..2.5>"),
                    },
                    ["sun_intensity", v] => match v.parse::<f32>() {
                        Ok(val) => {
                            rc.sky.sun_intensity = val.clamp(0.0, 3.0);
                            let applied = rc.sky.sun_intensity;
                            ctx.ok(format!("SUN INTENSITY -> {applied:.2}"));
                        }
                        Err(_) => ctx.err("Usage: sky sun_intensity <0.0..3.0>"),
                    },
                    ["fog", v] => match v.parse::<f32>() {
                        Ok(val) => {
                            rc.sky.fog_density = val.clamp(0.0, 1.5);
                            let applied = rc.sky.fog_density;
                            ctx.ok(format!("ATMOSPHERIC FOG -> {applied:.2}"));
                        }
                        Err(_) => ctx.err("Usage: sky fog <0.0..1.5>"),
                    },
                    _ => ctx.info("Type `sky ` and press TAB to browse sky & lighting options."),
                }
            },
        );
    }
}

/// Helper to filter `(value, description)` candidates by case-insensitive prefix.
pub fn filter_items(
    prefix: &str,
    entries: &[(&str, &str)],
    trailing_space: bool,
) -> Vec<CompletionItem> {
    let lower = prefix.to_ascii_lowercase();
    entries
        .iter()
        .filter(|&&(v, _)| v.starts_with(&lower))
        .map(|&(v, d)| CompletionItem {
            insert_text: v.to_string(),
            label: v.to_string(),
            description: d.to_string(),
            trailing_space,
        })
        .collect()
}

#[cfg(feature = "render-commands")]
fn complete_render_args(prev: &[&str], prefix: &str) -> Vec<CompletionItem> {
    match prev {
        [] => {
            let lower = prefix.to_ascii_lowercase();
            let subcmds: &[(&str, &str, &str, bool)] = &[
                ("info", "info", "Print current render configuration", false),
                ("mode", "mode <splat|forward>", "Switch Texel Splatting / Standard Forward", true),
                ("res", "res <64..512>", "Cubemap resolution (pixel size)", true),
                ("snap", "snap <0.05..4.0>", "World grid snap step (m)", true),
                ("scale", "scale <0.8..2.2>", "World-space splat quad overlap", true),
                ("surface", "surface <on|off>", "Align splats to surface plane", true),
                ("light", "light <flat|cel|pbr>", "Shading model", true),
                ("bands", "bands <1..16>", "Cel shading quantization bands", true),
                ("oklab", "oklab <on|off>", "Perceptual OKLab color-band posterization", true),
                ("bloom", "bloom <0.0..1.5>", "Soft screen-space HDR bloom intensity", true),
                ("shadows", "shadows <on|off>", "Toggle 2048x2048 PCF sun shadows", true),
                ("outline", "outline <on|off>", "Cubemap-space silhouette/crease outlines", true),
                ("palette", "palette <name>", "Color palette quantization", true),
                ("dither", "dither <0.0..0.35>", "Cubemap-locked Bayer dithering", true),
                ("grid", "grid <on|off>", "Toggle infinite world grid", true),
                ("colliders", "colliders <on|off>", "Toggle physics collider wireframes", true),
            ];
            subcmds
                .iter()
                .filter(|&&(k, _, _, _)| k.starts_with(&lower))
                .map(|&(k, lbl, desc, sp)| CompletionItem {
                    insert_text: k.to_string(),
                    label: lbl.to_string(),
                    description: desc.to_string(),
                    trailing_space: sp,
                })
                .collect()
        }
        [sub] => match sub.to_ascii_lowercase().as_str() {
            "mode" => filter_items(
                prefix,
                &[
                    ("splat", "Perspective-stable 3D pixel art (Texel Splatting)"),
                    ("forward", "Standard high-res perspective renderer"),
                ],
                false,
            ),
            "res" => filter_items(
                prefix,
                &[
                    ("96", "Chunky retro pixel art"),
                    ("128", "Classic low-res pixel art"),
                    ("192", "Balanced medium pixels"),
                    ("256", "Crisp default Texel Splatting"),
                    ("384", "Fine high-detail pixels"),
                    ("512", "Ultra-fine cubemap"),
                ],
                false,
            ),
            "snap" => filter_items(
                prefix,
                &[
                    ("0.0", "Exact camera origin (default, zero parallax holes)"),
                    ("0.25", "Tight world-grid snap (0.25m)"),
                    ("0.50", "Medium world-grid snap (0.50m)"),
                    ("1.00", "Wide translation-locked snap (1.0m)"),
                ],
                false,
            ),
            "scale" => filter_items(
                prefix,
                &[
                    ("1.00", "Exact 1:1 texel corners"),
                    ("1.04", "Default crisp watertight seam seal"),
                    ("1.15", "Thicker overlapping splats (for snap > 0)"),
                ],
                false,
            ),
            "light" => filter_items(
                prefix,
                &[
                    ("flat", "Simple flat directional shading"),
                    ("cel", "Stepped cel-shading with hemisphere ambient"),
                    ("pbr", "Quantized PBR with specular highlights"),
                ],
                false,
            ),
            "bands" => filter_items(
                prefix,
                &[
                    ("2", "2-tone high contrast"),
                    ("3", "3-tone comic"),
                    ("4", "4-tone default cel"),
                    ("6", "6-tone smooth retro"),
                    ("8", "8-tone rich shading"),
                ],
                false,
            ),
            "palette" => filter_items(
                prefix,
                &[
                    ("none", "Full linear RGB color"),
                    ("pico8", "PICO-8 16-color palette"),
                    ("gameboy", "Classic 4-shade GameBoy green"),
                    ("sweetie16", "Sweetie 16 indie palette"),
                    ("endesga16", "ENDESGA 16 warm retro palette"),
                ],
                false,
            ),
            "dither" => filter_items(
                prefix,
                &[
                    ("0.0", "No dithering"),
                    ("0.05", "Subtle cubemap-locked Bayer 4x4"),
                    ("0.12", "Strong retro dithering"),
                ],
                false,
            ),
            "bloom" => filter_items(
                prefix,
                &[
                    ("0.0", "No bloom"),
                    ("0.24", "Default subtle Shallot soft bloom"),
                    ("0.60", "Strong luminous bloom"),
                ],
                false,
            ),
            "surface" | "oklab" | "shadows" | "outline" | "grid" | "colliders" => {
                filter_items(prefix, &[("on", "Enable"), ("off", "Disable")], false)
            }
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

#[cfg(feature = "render-commands")]
fn complete_sky_args(prev: &[&str], prefix: &str) -> Vec<CompletionItem> {
    match prev {
        [] => {
            let lower = prefix.to_ascii_lowercase();
            let items: &[(&str, &str, &str, bool)] = &[
                ("day", "day", "Bright crisp daylight sky + warm sun", false),
                ("sunset", "sunset", "Golden hour warm orange horizon", false),
                ("dusk", "dusk", "Violet twilight + cool blue zenith", false),
                ("night", "night", "Moonlit deep indigo night sky", false),
                ("overcast", "overcast", "Soft diffused overcast sky", false),
                ("amber", "amber", "Stylized warm amber atmosphere", false),
                ("sun", "sun <elev> [azim]", "Set sun elevation & azimuth angles", true),
                ("intensity", "intensity <0..2.5>", "Sky hemisphere ambient light strength", true),
                ("sun_intensity", "sun_intensity <0..3>", "Direct sun light intensity", true),
                ("fog", "fog <0.0..1.5>", "Atmospheric distance fog density", true),
                ("on", "on", "Enable sky dome & sky lighting", false),
                ("off", "off", "Disable sky dome (solid void)", false),
                ("info", "info", "Print current sky & sun lighting info", false),
            ];
            items
                .iter()
                .filter(|&&(k, _, _, _)| k.starts_with(&lower))
                .map(|&(k, lbl, desc, sp)| CompletionItem {
                    insert_text: k.to_string(),
                    label: lbl.to_string(),
                    description: desc.to_string(),
                    trailing_space: sp,
                })
                .collect()
        }
        ["sun"] => filter_items(
            prefix,
            &[
                ("12", "Low sunset sun (12°)"),
                ("30", "Afternoon sun (30°)"),
                ("50", "Bright midday sun (50°)"),
                ("75", "High noon sun (75°)"),
            ],
            true,
        ),
        ["fog"] => filter_items(
            prefix,
            &[
                ("0.0", "No atmospheric fog"),
                ("0.16", "Subtle crisp daylight aerial haze"),
                ("0.45", "Dense misty atmosphere"),
            ],
            false,
        ),
        ["intensity"] | ["sun_intensity"] => filter_items(
            prefix,
            &[
                ("0.4", "Dim ambient"),
                ("0.8", "Balanced sky light"),
                ("1.3", "Bright vivid lighting"),
            ],
            false,
        ),
        _ => Vec::new(),
    }
}

/// Splits a command string into whitespace-separated tokens, supporting `"quoted strings"`.
pub fn tokenize_args(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in line.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

use crate::camera::{FlyCameraController, LiveInput};
#[cfg(feature = "debug-ui")]
use crate::debug_ui::DebugUiCallback;
use crate::debug_ui::{EngineTelemetry, NetTelemetry};
use crate::extract::{monotonic_now_ns, DebugLinesBuffer, ExtractRenderSystem, RenderExtractSink};
use approx_core::{
    triple_buffer, Access, ApproxWorld, Camera, CorePlugin, ExclusiveSystem, Plugin,
    PrevTransformsSavedThisTick, RenderSnapshot, SavePrevTransformsSystem, Schedule,
    ScheduleBuilder, Stage, System, SystemContext, Transform, TripleBufferReader, WorldId,
};
use approx_render::{ApproxRenderer, RenderConfig, RenderStats};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowAttributes, WindowId};

#[cfg(windows)]
mod win_timer {
    #[link(name = "winmm")]
    extern "system" {
        fn timeBeginPeriod(uPeriod: u32) -> u32;
        fn timeEndPeriod(uPeriod: u32) -> u32;
    }

    /// RAII guard enabling 1 ms OS timer granularity on Windows so the simulation thread
    /// never stalls for the default 15.625 ms Windows timer tick.
    pub struct HighResTimerGuard;

    impl HighResTimerGuard {
        pub fn acquire() -> Self {
            // SAFETY: Standard Win32 multimedia timer API; paired with `timeEndPeriod(1)` on drop.
            unsafe {
                let _ = timeBeginPeriod(1);
            }
            Self
        }
    }

    impl Drop for HighResTimerGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = timeEndPeriod(1);
            }
        }
    }
}

/// Application window & threading configuration.
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub fixed_hz: f32,
    /// When `true`, simulation ticks execute on a dedicated background thread and publish
    /// lock-free `RenderSnapshot`s via `TripleBuffer` to the render thread.
    pub threaded_simulation: bool,
    pub show_debug_ui: bool,
    pub enable_fly_camera: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            title: "approximate".to_string(),
            width: 1280,
            height: 720,
            fixed_hz: 60.0,
            threaded_simulation: true,
            show_debug_ui: true,
            enable_fly_camera: true,
        }
    }
}

/// Setup context passed once after GPU & `ApproxRenderer` initialize.
pub struct SetupContext<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub renderer: &'a mut ApproxRenderer,
    pub world: &'a mut ApproxWorld,
    pub schedule: &'a mut ScheduleBuilder,
    pub render_config: &'a mut RenderConfig,
}

/// Context handed to external UI overlays (such as `approx_console` or custom game HUDs).
#[cfg(feature = "debug-ui")]
pub struct OverlayContext<'a> {
    pub render_config: &'a mut RenderConfig,
    pub render_stats: RenderStats,
    pub telemetry: EngineTelemetry,
    pub draw_colliders: &'a mut bool,
    /// Physical keys pressed since the previous frame (layout-independent, e.g. `KeyCode::Backquote` works on RU/EN).
    pub just_pressed_keys: &'a [KeyCode],
    /// Set to `true` to cleanly close the application window.
    pub request_exit: bool,
    /// Set to `true` when the overlay captures keyboard/mouse input (suspends gameplay & fly camera input).
    pub capture_input: bool,
}

#[cfg(feature = "debug-ui")]
pub type OverlayCallback = Box<dyn FnMut(&egui::Context, &mut OverlayContext<'_>)>;

type SetupCallback = Box<dyn FnOnce(&mut SetupContext<'_>)>;
type WorldInitStep = Box<dyn FnOnce(&mut ApproxWorld, &mut ScheduleBuilder)>;
type PerTickHook = Box<dyn FnMut(&mut ApproxWorld, &LiveInput, u64) + Send>;

/// Shared atomic telemetry written by the simulation thread and read by the render thread.
struct SharedSimMetrics {
    tick: AtomicU64,
    tick_us: AtomicU64,
    draw_colliders: AtomicBool,
    input_captured: AtomicBool,
    rtt_ms: AtomicU64,
    rollbacks: AtomicU64,
    has_net: AtomicBool,
}

impl Default for SharedSimMetrics {
    fn default() -> Self {
        Self {
            tick: AtomicU64::new(0),
            tick_us: AtomicU64::new(0),
            draw_colliders: AtomicBool::new(false),
            input_captured: AtomicBool::new(false),
            rtt_ms: AtomicU64::new(0),
            rollbacks: AtomicU64::new(0),
            has_net: AtomicBool::new(false),
        }
    }
}

/// High-level `approximate` desktop application host decoupling simulation and rendering.
///
/// Designed as a modular constructor: compose games by chaining `.add_plugin(...)`,
/// `.insert_resource(...)`, `.add_system(...)`, `.on_setup(...)`, `.on_tick(...)`, and `.on_overlay(...)`.
pub struct App {
    pub config: AppConfig,
    pub render_config: RenderConfig,
    init_steps: Vec<WorldInitStep>,
    setup_fn: Option<SetupCallback>,
    per_tick_hook: Option<PerTickHook>,
    #[cfg(feature = "debug-ui")]
    extra_ui: Option<DebugUiCallback>,
    #[cfg(feature = "debug-ui")]
    overlay_fn: Option<OverlayCallback>,
}

impl App {
    pub fn new(config: AppConfig) -> Self {
        Self {
            config,
            render_config: RenderConfig::default(),
            init_steps: Vec::new(),
            setup_fn: None,
            per_tick_hook: None,
            #[cfg(feature = "debug-ui")]
            extra_ui: None,
            #[cfg(feature = "debug-ui")]
            overlay_fn: None,
        }
    }

    /// Installs a modular [`Plugin`] (e.g. `PhysicsPlugin`, `NetPlugin`, or a custom game plugin)
    /// before `on_setup` runs.
    pub fn add_plugin<P: Plugin>(mut self, plugin: P) -> Self {
        self.init_steps.push(Box::new(move |world, schedule| {
            plugin.build(world, schedule);
        }));
        self
    }

    /// Inserts a resource into `ApproxWorld` before `on_setup` runs.
    pub fn insert_resource<T: Send + Sync + 'static>(mut self, resource: T) -> Self {
        self.init_steps.push(Box::new(move |world, _schedule| {
            world.resources.insert(resource);
        }));
        self
    }

    /// Registers a parallel ECS system into the DAG schedule.
    pub fn add_system<S: System>(mut self, stage: Stage, system: S) -> Self {
        self.init_steps.push(Box::new(move |_world, schedule| {
            schedule.add_system(stage, system);
        }));
        self
    }

    /// Registers a closure-backed parallel ECS system into the DAG schedule.
    pub fn add_system_fn<F>(
        mut self,
        stage: Stage,
        name: &'static str,
        access: Access,
        func: F,
    ) -> Self
    where
        F: FnMut(&mut SystemContext<'_>) + Send + Sync + 'static,
    {
        self.init_steps.push(Box::new(move |_world, schedule| {
            schedule.add_fn(stage, name, access, func);
        }));
        self
    }

    /// Registers an exclusive ECS system into the DAG schedule.
    pub fn add_exclusive_system<S: ExclusiveSystem>(mut self, stage: Stage, system: S) -> Self {
        self.init_steps.push(Box::new(move |_world, schedule| {
            schedule.add_exclusive(stage, system);
        }));
        self
    }

    pub fn with_render_config(mut self, rc: RenderConfig) -> Self {
        self.render_config = rc;
        self
    }

    pub fn on_setup<F>(mut self, f: F) -> Self
    where
        F: FnOnce(&mut SetupContext<'_>) + 'static,
    {
        self.setup_fn = Some(Box::new(f));
        self
    }

    /// Optional hook invoked right before each fixed simulation tick (runs on the sim thread!).
    pub fn on_tick<F>(mut self, f: F) -> Self
    where
        F: FnMut(&mut ApproxWorld, &LiveInput, u64) + Send + 'static,
    {
        self.per_tick_hook = Some(Box::new(f));
        self
    }

    #[cfg(feature = "debug-ui")]
    pub fn on_debug_ui<F>(mut self, f: F) -> Self
    where
        F: FnMut(&mut egui::Ui) + 'static,
    {
        self.extra_ui = Some(Box::new(f));
        self
    }

    /// Registers an external UI overlay (such as the standalone `approx_console` crate).
    /// Works even when `config.show_debug_ui` is `false`.
    #[cfg(feature = "debug-ui")]
    pub fn on_overlay<F>(mut self, f: F) -> Self
    where
        F: FnMut(&egui::Context, &mut OverlayContext<'_>) + 'static,
    {
        self.overlay_fn = Some(Box::new(f));
        self
    }

    pub fn run(self) -> Result<(), String> {
        let event_loop = EventLoop::new().map_err(|e| format!("EventLoop error: {e}"))?;
        event_loop.set_control_flow(ControlFlow::Poll);

        let mut handler = RunningApp {
            config: self.config,
            render_config: self.render_config,
            init_steps: self.init_steps,
            setup_fn: self.setup_fn,
            per_tick_hook: self.per_tick_hook,
            #[cfg(feature = "debug-ui")]
            extra_ui: self.extra_ui,
            #[cfg(feature = "debug-ui")]
            overlay_fn: self.overlay_fn,
            runtime: None,
        };

        event_loop
            .run_app(&mut handler)
            .map_err(|e| format!("EventLoop run error: {e}"))
    }
}

struct SyncSimState {
    world: ApproxWorld,
    schedule: Schedule,
    per_tick_hook: Option<PerTickHook>,
    fly_cam: FlyCameraController,
    start_time: Instant,
    last_step: Instant,
}

struct AppRuntime {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_config: wgpu::SurfaceConfiguration,
    renderer: ApproxRenderer,
    snapshot_reader: TripleBufferReader<RenderSnapshot>,
    live_input: Arc<Mutex<LiveInput>>,
    sim_metrics: Arc<SharedSimMetrics>,
    stop_flag: Arc<AtomicBool>,
    sim_thread: Option<JoinHandle<()>>,
    sync_sim: Option<SyncSimState>,
    draw_colliders: bool,
    just_pressed_keys: Vec<KeyCode>,
    last_frame: Instant,
    smoothed_fps: f32,
    #[cfg(feature = "debug-ui")]
    egui_ctx: egui::Context,
    #[cfg(feature = "debug-ui")]
    egui_winit: egui_winit::State,
    #[cfg(feature = "debug-ui")]
    egui_renderer: egui_wgpu::Renderer,
}

impl Drop for AppRuntime {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.sim_thread.take() {
            let _ = handle.join();
        }
    }
}

struct RunningApp {
    config: AppConfig,
    render_config: RenderConfig,
    init_steps: Vec<WorldInitStep>,
    setup_fn: Option<SetupCallback>,
    per_tick_hook: Option<PerTickHook>,
    #[cfg(feature = "debug-ui")]
    extra_ui: Option<DebugUiCallback>,
    #[cfg(feature = "debug-ui")]
    overlay_fn: Option<OverlayCallback>,
    runtime: Option<AppRuntime>,
}

impl ApplicationHandler for RunningApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.runtime.is_some() {
            return;
        }

        let attrs = WindowAttributes::default()
            .with_title(self.config.title.clone())
            .with_inner_size(PhysicalSize::new(self.config.width, self.config.height));
        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .expect("Failed to create window"),
        );

        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..Default::default()
        });
        let surface = instance
            .create_surface(Arc::clone(&window))
            .expect("Failed to create wgpu surface");

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .expect("No compatible GPU adapter found");

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("approx_device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .expect("Failed to create wgpu device");

        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);
        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| f.is_srgb())
            .unwrap_or(caps.formats[0]);

        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width,
            height,
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &surface_config);

        let mut renderer = ApproxRenderer::new(
            &device,
            format,
            width,
            height,
            self.render_config.cubemap_resolution,
        );

        // Initialize Core World + Schedule + Lock-free TripleBuffer
        let (writer, reader) = triple_buffer::<RenderSnapshot>();
        let mut world = ApproxWorld::new(WorldId(1)).with_hz(self.config.fixed_hz);
        world.resources.insert(RenderExtractSink::new(writer));
        world.resources.insert(DebugLinesBuffer::default());

        let mut schedule_builder = ScheduleBuilder::new();
        CorePlugin.build(&mut world, &mut schedule_builder);
        schedule_builder.add_exclusive(Stage::Extract, ExtractRenderSystem);

        // Apply modular plugins, resources, and systems registered via `App::add_plugin` / `add_system`
        for step in self.init_steps.drain(..) {
            step(&mut world, &mut schedule_builder);
        }

        if let Some(setup) = self.setup_fn.take() {
            let mut ctx = SetupContext {
                device: &device,
                queue: &queue,
                renderer: &mut renderer,
                world: &mut world,
                schedule: &mut schedule_builder,
                render_config: &mut self.render_config,
            };
            setup(&mut ctx);
        }

        // Capture initial camera orientation for fly controller
        let initial_fly = world
            .ecs
            .query::<(&Camera, &Transform)>()
            .iter()
            .find(|(_, (c, _))| c.active)
            .map(|(_, (_, tf))| FlyCameraController::from_transform(tf))
            .unwrap_or_default();

        let mut schedule = schedule_builder.build();
        // Run initial extract so first rendered frame already has full scene geometry
        schedule.run_stage(Stage::Transform, &mut world);
        schedule.run_stage(Stage::Extract, &mut world);

        let live_input = Arc::new(Mutex::new(LiveInput::default()));
        let sim_metrics = Arc::new(SharedSimMetrics::default());
        let stop_flag = Arc::new(AtomicBool::new(false));
        let draw_colliders = false;
        sim_metrics
            .draw_colliders
            .store(draw_colliders, Ordering::Relaxed);

        let (sim_thread, sync_sim) = if self.config.threaded_simulation {
            let input_clone = Arc::clone(&live_input);
            let metrics_clone = Arc::clone(&sim_metrics);
            let stop_clone = Arc::clone(&stop_flag);
            let enable_fly = self.config.enable_fly_camera;
            let mut hook = self.per_tick_hook.take();
            let mut fly_cam = initial_fly;

            let handle = std::thread::Builder::new()
                .name("approx-sim".to_string())
                .spawn(move || {
                    #[cfg(windows)]
                    let _high_res_timer = win_timer::HighResTimerGuard::acquire();

                    let start = Instant::now();
                    let mut last = Instant::now();
                    while !stop_clone.load(Ordering::Relaxed) {
                        let now = Instant::now();
                        let real_dt = (now - last).as_secs_f32();
                        last = now;

                        let steps = world.timestep.accumulate(real_dt);
                        let draw_cols = metrics_clone.draw_colliders.load(Ordering::Relaxed);
                        let tick_origin_ns = monotonic_now_ns()
                            .saturating_sub((world.timestep.accumulator as f64 * 1e9) as u64);
                        if let Some(sink) = world.resources.get_mut::<RenderExtractSink>() {
                            sink.draw_colliders = draw_cols;
                            sink.tick_origin_ns = tick_origin_ns;
                        }

                        if steps > 0 {
                            let t0 = Instant::now();
                            for _ in 0..steps {
                                // Save `PrevTransform` BEFORE camera & gameplay hooks mutate transforms
                                // so Camera, Player, Physics bodies & Remote net entities ALL interpolate smoothly!
                                SavePrevTransformsSystem::save_all(&mut world);
                                world.resources.insert(PrevTransformsSavedThisTick(true));

                                let now_ms = start.elapsed().as_millis() as u64;
                                let captured = metrics_clone.input_captured.load(Ordering::Relaxed);
                                if enable_fly && !captured {
                                    if let Ok(mut inp) = input_clone.lock() {
                                        update_active_camera(&mut world, &mut fly_cam, &mut inp);
                                    }
                                }
                                if let Some(h) = hook.as_mut() {
                                    let snap_inp = if captured {
                                        if let Ok(mut g) = input_clone.lock() {
                                            let _ = g.take_mouse_delta();
                                            let _ = g.take_scroll_delta();
                                        }
                                        LiveInput::default()
                                    } else if let Ok(mut g) = input_clone.lock() {
                                        let mut cloned = g.clone();
                                        if !enable_fly {
                                            cloned.mouse_delta = g.take_mouse_delta();
                                            cloned.scroll_delta = g.take_scroll_delta();
                                        }
                                        cloned
                                    } else {
                                        LiveInput::default()
                                    };
                                    h(&mut world, &snap_inp, now_ms);
                                }
                                schedule.run_tick(&mut world, true);
                            }
                            let elapsed_us = t0.elapsed().as_micros() as u64 / steps as u64;
                            metrics_clone.tick.store(world.tick.0, Ordering::Relaxed);
                            metrics_clone.tick_us.store(elapsed_us, Ordering::Relaxed);
                            if let Some(nt) = world.resources.get::<NetTelemetry>() {
                                metrics_clone.has_net.store(nt.active, Ordering::Relaxed);
                                metrics_clone.rtt_ms.store(nt.rtt_ms, Ordering::Relaxed);
                                metrics_clone.rollbacks.store(nt.rollbacks, Ordering::Relaxed);
                            }
                        } else {
                            let remaining_sec =
                                (world.timestep.fixed_dt - world.timestep.accumulator).max(0.0);
                            if remaining_sec > 0.0025 {
                                let sleep_ms =
                                    ((remaining_sec - 0.002) * 1000.0).max(1.0) as u64;
                                std::thread::sleep(Duration::from_millis(sleep_ms));
                            } else {
                                std::thread::yield_now();
                            }
                        }
                    }
                })
                .expect("Failed to spawn simulation thread");
            (Some(handle), None)
        } else {
            (
                None,
                Some(SyncSimState {
                    world,
                    schedule,
                    per_tick_hook: self.per_tick_hook.take(),
                    fly_cam: initial_fly,
                    start_time: Instant::now(),
                    last_step: Instant::now(),
                }),
            )
        };

        #[cfg(feature = "debug-ui")]
        let (egui_ctx, egui_winit, egui_renderer) = {
            let ctx = egui::Context::default();
            let state = egui_winit::State::new(
                ctx.clone(),
                egui::ViewportId::ROOT,
                &window,
                Some(window.scale_factor() as f32),
                None,
                None,
            );
            let egui_rend = egui_wgpu::Renderer::new(&device, format, None, 1, false);
            (ctx, state, egui_rend)
        };

        self.runtime = Some(AppRuntime {
            window,
            surface,
            device,
            queue,
            surface_config,
            renderer,
            snapshot_reader: reader,
            live_input,
            sim_metrics,
            stop_flag,
            sim_thread,
            sync_sim,
            draw_colliders,
            just_pressed_keys: Vec::new(),
            last_frame: Instant::now(),
            smoothed_fps: 60.0,
            #[cfg(feature = "debug-ui")]
            egui_ctx,
            #[cfg(feature = "debug-ui")]
            egui_winit,
            #[cfg(feature = "debug-ui")]
            egui_renderer,
        });
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: DeviceId,
        event: DeviceEvent,
    ) {
        let Some(rt) = &mut self.runtime else { return };
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            if let Ok(mut inp) = rt.live_input.lock() {
                inp.mouse_delta[0] += dx as f32;
                inp.mouse_delta[1] += dy as f32;
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        let Some(rt) = &mut self.runtime else { return };

        #[cfg(feature = "debug-ui")]
        let egui_active = self.config.show_debug_ui || self.overlay_fn.is_some();
        #[cfg(feature = "debug-ui")]
        let egui_consumed = if egui_active {
            rt.egui_winit.on_window_event(&rt.window, &event).consumed
        } else {
            false
        };
        #[cfg(not(feature = "debug-ui"))]
        let egui_consumed = false;

        match event {
            WindowEvent::CloseRequested => {
                event_loop.exit();
            }
            WindowEvent::Resized(new_size) => {
                let w = new_size.width.max(1);
                let h = new_size.height.max(1);
                rt.surface_config.width = w;
                rt.surface_config.height = h;
                rt.surface.configure(&rt.device, &rt.surface_config);
                rt.renderer.resize(&rt.device, w, h);
            }
            WindowEvent::KeyboardInput { event: key_ev, .. } => {
                if let PhysicalKey::Code(code) = key_ev.physical_key {
                    if key_ev.state == ElementState::Pressed && !key_ev.repeat {
                        rt.just_pressed_keys.push(code);
                    }
                    if let Ok(mut inp) = rt.live_input.lock() {
                        match key_ev.state {
                            ElementState::Pressed => {
                                inp.pressed_keys.insert(code);
                            }
                            ElementState::Released => {
                                inp.pressed_keys.remove(&code);
                            }
                        }
                    }
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if !egui_consumed || state == ElementState::Released {
                    if let Ok(mut inp) = rt.live_input.lock() {
                        let down = state == ElementState::Pressed;
                        match button {
                            MouseButton::Right => inp.rmb_held = down,
                            MouseButton::Left => inp.lmb_held = down,
                            _ => {}
                        }
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } if !egui_consumed => {
                let scroll = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 * 0.05,
                };
                if let Ok(mut inp) = rt.live_input.lock() {
                    inp.scroll_delta += scroll;
                }
            }
            WindowEvent::RedrawRequested => {
                let now = Instant::now();
                let frame_dt = (now - rt.last_frame).as_secs_f32().max(1e-5);
                rt.last_frame = now;
                rt.smoothed_fps = rt.smoothed_fps * 0.9 + (1.0 / frame_dt) * 0.1;

                // Optional synchronous simulation stepping
                if let Some(sync) = &mut rt.sync_sim {
                    let real_dt = (now - sync.last_step).as_secs_f32();
                    sync.last_step = now;
                    let steps = sync.world.timestep.accumulate(real_dt);
                    if let Some(sink) = sync.world.resources.get_mut::<RenderExtractSink>() {
                        sink.draw_colliders = rt.draw_colliders;
                    }
                    if steps > 0 {
                        let t0 = Instant::now();
                        let captured = rt.sim_metrics.input_captured.load(Ordering::Relaxed);
                        for _ in 0..steps {
                            SavePrevTransformsSystem::save_all(&mut sync.world);
                            sync.world
                                .resources
                                .insert(PrevTransformsSavedThisTick(true));

                            let now_ms = sync.start_time.elapsed().as_millis() as u64;
                            if self.config.enable_fly_camera && !captured {
                                if let Ok(mut inp) = rt.live_input.lock() {
                                    update_active_camera(&mut sync.world, &mut sync.fly_cam, &mut inp);
                                }
                            }
                            if let Some(h) = sync.per_tick_hook.as_mut() {
                                let snap_inp = if captured {
                                    if let Ok(mut g) = rt.live_input.lock() {
                                        let _ = g.take_mouse_delta();
                                        let _ = g.take_scroll_delta();
                                    }
                                    LiveInput::default()
                                } else if let Ok(mut g) = rt.live_input.lock() {
                                    let mut cloned = g.clone();
                                    if !self.config.enable_fly_camera {
                                        cloned.mouse_delta = g.take_mouse_delta();
                                        cloned.scroll_delta = g.take_scroll_delta();
                                    }
                                    cloned
                                } else {
                                    LiveInput::default()
                                };
                                h(&mut sync.world, &snap_inp, now_ms);
                            }
                            sync.schedule.run_tick(&mut sync.world, true);
                        }
                        let us = t0.elapsed().as_micros() as u64 / steps as u64;
                        rt.sim_metrics.tick.store(sync.world.tick.0, Ordering::Relaxed);
                        rt.sim_metrics.tick_us.store(us, Ordering::Relaxed);
                        if let Some(nt) = sync.world.resources.get::<NetTelemetry>() {
                            rt.sim_metrics.has_net.store(nt.active, Ordering::Relaxed);
                            rt.sim_metrics.rtt_ms.store(nt.rtt_ms, Ordering::Relaxed);
                            rt.sim_metrics.rollbacks.store(nt.rollbacks, Ordering::Relaxed);
                        }
                    }
                } else {
                    rt.sim_metrics
                        .draw_colliders
                        .store(rt.draw_colliders, Ordering::Relaxed);
                }

                // Acquire surface texture
                let frame = match rt.surface.get_current_texture() {
                    Ok(f) => f,
                    Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                        rt.surface.configure(&rt.device, &rt.surface_config);
                        return;
                    }
                    Err(wgpu::SurfaceError::OutOfMemory) => {
                        event_loop.exit();
                        return;
                    }
                    Err(_) => return,
                };
                let target_view = frame.texture.create_view(&Default::default());
                let mut encoder =
                    rt.device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("approx_frame_encoder"),
                        });

                // Render latest lock-free snapshot from TripleBuffer with live render-thread alpha (zero alloc!)
                let live_snap = rt.snapshot_reader.read_mut();
                if self.config.threaded_simulation
                    && live_snap.fixed_dt > 0.0
                    && live_snap.published_at_ns > 0
                {
                    let now_ns = monotonic_now_ns();
                    let elapsed_sec =
                        now_ns.saturating_sub(live_snap.published_at_ns) as f64 * 1e-9;
                    live_snap.alpha = (elapsed_sec as f32 / live_snap.fixed_dt).clamp(0.0, 1.0);
                }
                rt.renderer.render_to_view(
                    &rt.device,
                    &rt.queue,
                    &mut encoder,
                    &target_view,
                    live_snap,
                    &self.render_config,
                );

                // Optional egui inspector and/or external game overlay (e.g. `approx_console`)
                let just_pressed = std::mem::take(&mut rt.just_pressed_keys);
                let mut should_exit = false;

                #[cfg(feature = "debug-ui")]
                if self.config.show_debug_ui || self.overlay_fn.is_some() {
                    let raw_input = rt.egui_winit.take_egui_input(&rt.window);
                    let telemetry = EngineTelemetry {
                        fps: rt.smoothed_fps,
                        frame_ms: frame_dt * 1000.0,
                        tick: rt.sim_metrics.tick.load(Ordering::Relaxed),
                        tick_ms: rt.sim_metrics.tick_us.load(Ordering::Relaxed) as f32 / 1000.0,
                        threaded_sim: self.config.threaded_simulation,
                        rtt_ms: if rt.sim_metrics.has_net.load(Ordering::Relaxed) {
                            Some(rt.sim_metrics.rtt_ms.load(Ordering::Relaxed))
                        } else {
                            None
                        },
                        rollbacks: if rt.sim_metrics.has_net.load(Ordering::Relaxed) {
                            Some(rt.sim_metrics.rollbacks.load(Ordering::Relaxed))
                        } else {
                            None
                        },
                    };

                    let render_stats = rt.renderer.stats;
                    let draw_cols = &mut rt.draw_colliders;
                    let rc = &mut self.render_config;
                    let extra_ui = &mut self.extra_ui;
                    let show_inspector = self.config.show_debug_ui;
                    let overlay_fn = &mut self.overlay_fn;
                    let mut captured_input = false;

                    let full_output = rt.egui_ctx.run(raw_input, |ctx| {
                        if show_inspector {
                            crate::debug_ui::draw_inspector_ui(
                                ctx,
                                rc,
                                render_stats,
                                telemetry,
                                draw_cols,
                                extra_ui,
                            );
                        }
                        if let Some(overlay) = overlay_fn.as_mut() {
                            let mut octx = OverlayContext {
                                render_config: rc,
                                render_stats,
                                telemetry,
                                draw_colliders: draw_cols,
                                just_pressed_keys: &just_pressed,
                                request_exit: false,
                                capture_input: false,
                            };
                            overlay(ctx, &mut octx);
                            if octx.request_exit {
                                should_exit = true;
                            }
                            if octx.capture_input {
                                captured_input = true;
                            }
                        }
                    });

                    rt.sim_metrics
                        .input_captured
                        .store(captured_input, Ordering::Relaxed);

                    rt.egui_winit
                        .handle_platform_output(&rt.window, full_output.platform_output);
                    let tris = rt
                        .egui_ctx
                        .tessellate(full_output.shapes, full_output.pixels_per_point);
                    for (id, img_delta) in &full_output.textures_delta.set {
                        rt.egui_renderer
                            .update_texture(&rt.device, &rt.queue, *id, img_delta);
                    }
                    let screen_desc = egui_wgpu::ScreenDescriptor {
                        size_in_pixels: [rt.surface_config.width, rt.surface_config.height],
                        pixels_per_point: full_output.pixels_per_point,
                    };
                    rt.egui_renderer.update_buffers(
                        &rt.device,
                        &rt.queue,
                        &mut encoder,
                        &tris,
                        &screen_desc,
                    );
                    {
                        let rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                            label: Some("approx_egui_pass"),
                            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                                view: &target_view,
                                resolve_target: None,
                                ops: wgpu::Operations {
                                    load: wgpu::LoadOp::Load,
                                    store: wgpu::StoreOp::Store,
                                },
                            })],
                            depth_stencil_attachment: None,
                            occlusion_query_set: None,
                            timestamp_writes: None,
                        });
                        rt.egui_renderer.render(
                            &mut rpass.forget_lifetime(),
                            &tris,
                            &screen_desc,
                        );
                    }
                    for id in &full_output.textures_delta.free {
                        rt.egui_renderer.free_texture(id);
                    }
                }

                rt.queue.submit(std::iter::once(encoder.finish()));
                frame.present();

                if should_exit {
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(rt) = &self.runtime {
            rt.window.request_redraw();
        }
    }
}

fn update_active_camera(
    world: &mut ApproxWorld,
    fly: &mut FlyCameraController,
    input: &mut LiveInput,
) {
    let dt = world.timestep.fixed_dt;
    for (_, (cam, tf)) in world.ecs.query_mut::<(&Camera, &mut Transform)>() {
        if cam.active {
            fly.update(tf, input, dt);
            break;
        }
    }
}

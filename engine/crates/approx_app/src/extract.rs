use approx_core::{
    ApproxWorld, Camera, CameraSnapshot, ExclusiveSystem, GlobalTransform, Light, LightSnapshot,
    MaterialHandle, MeshHandle, PrevGlobalTransform, PrevTransform, RenderInstance, RenderSnapshot,
    Transform, TripleBufferWriter,
};
use approx_net::{ErrorSmoother, NetId};
use approx_physics::PhysicsWorld;
use glam::Vec3;
use std::sync::OnceLock;
use std::time::Instant;

static ENGINE_EPOCH: OnceLock<Instant> = OnceLock::new();

#[inline]
pub fn monotonic_now_ns() -> u64 {
    ENGINE_EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_nanos() as u64
}

/// Resource holding the lock-free `TripleBufferWriter<RenderSnapshot>` inside `ApproxWorld`.
pub struct RenderExtractSink {
    pub writer: TripleBufferWriter<RenderSnapshot>,
    pub draw_colliders: bool,
    pub collider_color: [f32; 4],
    /// Exact mathematical fixed-tick timestamp (ns) set by the simulation loop for jitter-free `alpha`.
    pub tick_origin_ns: u64,
}

impl RenderExtractSink {
    pub fn new(writer: TripleBufferWriter<RenderSnapshot>) -> Self {
        Self {
            writer,
            draw_colliders: true,
            collider_color: [0.25, 0.95, 0.55, 0.85],
            tick_origin_ns: 0,
        }
    }
}

/// Resource allowing gameplay/net systems to push per-tick debug lines into `RenderSnapshot`.
#[derive(Default)]
pub struct DebugLinesBuffer {
    pub lines: Vec<approx_core::DebugLine>,
}

/// Exclusive `Stage::Extract` system extracting a zero-alloc `RenderSnapshot` into `TripleBuffer`.
pub struct ExtractRenderSystem;

impl ExclusiveSystem for ExtractRenderSystem {
    fn name(&self) -> &'static str {
        "app::extract_render_snapshot"
    }

    fn run_exclusive(&mut self, world: &mut ApproxWorld) {
        let Some(mut sink) = world.resources.remove::<RenderExtractSink>() else {
            return;
        };

        let alpha = world.timestep.alpha();
        let fixed_dt = world.timestep.fixed_dt;
        let published_at_ns = if sink.tick_origin_ns > 0 {
            sink.tick_origin_ns
        } else {
            monotonic_now_ns().saturating_sub((world.timestep.accumulator as f64 * 1e9) as u64)
        };
        let tick = world.tick;
        let smoother = world.resources.get::<ErrorSmoother>();
        let phys = world.resources.get::<PhysicsWorld>();

        {
            let snap = sink.writer.back_mut();
            snap.clear();
            snap.tick = tick;
            snap.alpha = alpha;
            snap.fixed_dt = fixed_dt;
            snap.published_at_ns = published_at_ns;

            // Active camera
            for (entity, (cam, tf)) in world.ecs.query::<(&Camera, &Transform)>().iter() {
                if cam.active {
                    let prev_tf = world
                        .ecs
                        .get::<&PrevTransform>(entity)
                        .map(|p| p.0)
                        .unwrap_or(*tf);
                    snap.camera = CameraSnapshot {
                        prev_transform: prev_tf,
                        curr_transform: *tf,
                        fov_y_rad: cam.fov_y_rad,
                        near: cam.near,
                        far: cam.far,
                    };
                    break;
                }
            }

            // Renderable instances
            for (entity, (mesh, mat, tf)) in world
                .ecs
                .query::<(&MeshHandle, &MaterialHandle, &Transform)>()
                .iter()
            {
                let curr_model = world
                    .ecs
                    .get::<&GlobalTransform>(entity)
                    .map(|g| g.0)
                    .unwrap_or_else(|_| tf.to_matrix());
                let prev_model = world
                    .ecs
                    .get::<&PrevGlobalTransform>(entity)
                    .map(|pg| pg.0)
                    .or_else(|_| world.ecs.get::<&PrevTransform>(entity).map(|p| p.0.to_matrix()))
                    .unwrap_or(curr_model);

                let error_offset = if let Some(sm) = smoother {
                    world
                        .ecs
                        .get::<&NetId>(entity)
                        .map(|nid| sm.offset_for(*nid))
                        .unwrap_or(Vec3::ZERO)
                } else {
                    Vec3::ZERO
                };

                snap.instances.push(RenderInstance {
                    mesh: mesh.0,
                    material: mat.0,
                    prev_model,
                    curr_model,
                    error_offset,
                });
            }

            // Lights
            for (_, (light, tf)) in world.ecs.query::<(&Light, &Transform)>().iter() {
                let dir = (tf.rotation * Vec3::NEG_Z).normalize_or_zero();
                snap.lights.push(LightSnapshot {
                    kind: light.kind,
                    position: tf.position,
                    direction: dir,
                    color: light.color,
                    intensity: light.intensity,
                });
            }

            // Physics collider wireframes
            if sink.draw_colliders {
                if let Some(pw) = phys {
                    snap.debug_lines
                        .extend(pw.collect_debug_lines(sink.collider_color));
                }
            }
        }

        // Optional custom debug lines
        if let Some(buf) = world.resources.get_mut::<DebugLinesBuffer>() {
            let snap = sink.writer.back_mut();
            snap.debug_lines.append(&mut buf.lines);
        }

        sink.writer.publish();
        world.resources.insert(sink);
    }
}

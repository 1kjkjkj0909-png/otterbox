//! Example 03: Interactive 3D Pixel Art (`Texel Splatting`) + Deterministic Physics showcase.
//!
//! Loads `machine_gun.glb`, `sniper_rifle.glb`, and `steam_turbine.glb` from the workspace root
//! onto rotating pedestals alongside a physics sandbox of falling blocks and spheres.

use approximate::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Spin(f32);

fn main() {
    approximate::env_logger::init();

    let app = App::new(AppConfig {
        title: "approximate :: Texel Splatting + Physics Showcase".to_string(),
        width: 1280,
        height: 720,
        fixed_hz: 60.0,
        threaded_simulation: true,
        show_debug_ui: true,
        enable_fly_camera: true,
    })
    .with_render_config(RenderConfig {
        mode: RenderMode::TexelSplatting,
        cubemap_resolution: 256,
        lighting_mode: LightingMode::Cel,
        shading_bands: 6,
        outline_enabled: true,
        ..Default::default()
    })
    .add_plugin(PhysicsPlugin::default())
    .add_system_fn(
        Stage::Gameplay,
        "spin_pedestals",
        Access::new()
            .read_component::<Spin>()
            .write_component::<Transform>(),
        |sctx| {
            let dt = sctx.fixed_dt();
            for (_, (spin, tf)) in sctx.query::<(&Spin, &mut Transform)>().iter() {
                tf.rotation = Quat::from_rotation_y(spin.0 * dt) * tf.rotation;
            }
        },
    )
    .on_setup(|ctx| {
        // Upload procedural meshes & materials
        let floor_mesh = ctx
            .renderer
            .assets
            .upload_mesh(ctx.device, &CpuMesh::cuboid(14.0, 0.25, 14.0));
        let box_mesh = ctx
            .renderer
            .assets
            .upload_mesh(ctx.device, &CpuMesh::cuboid(0.45, 0.45, 0.45));
        let ball_mesh = ctx
            .renderer
            .assets
            .upload_mesh(ctx.device, &CpuMesh::sphere(0.45, 14, 20));
        let pedestal_mesh = ctx
            .renderer
            .assets
            .upload_mesh(ctx.device, &CpuMesh::cuboid(1.1, 0.35, 1.1));

        let mat_floor = ctx
            .renderer
            .assets
            .add_material(MaterialData::color(0.22, 0.25, 0.30));
        let mat_pedestal = ctx
            .renderer
            .assets
            .add_material(MaterialData::color(0.32, 0.36, 0.42));
        let mat_white = ctx
            .renderer
            .assets
            .add_material(MaterialData::color(1.0, 1.0, 1.0));
        let palette_mats = [
            ctx.renderer
                .assets
                .add_material(MaterialData::color(0.92, 0.35, 0.30)),
            ctx.renderer
                .assets
                .add_material(MaterialData::color(0.95, 0.72, 0.26)),
            ctx.renderer
                .assets
                .add_material(MaterialData::color(0.30, 0.78, 0.56)),
            ctx.renderer
                .assets
                .add_material(MaterialData::color(0.32, 0.62, 0.94)),
            ctx.renderer
                .assets
                .add_material(MaterialData::color(0.76, 0.44, 0.88)),
        ];

        // Camera & Directional Sun
        ctx.world.ecs.spawn((
            Transform::from_xyz(0.0, 4.5, 10.5).looking_at(Vec3::new(0.0, 1.5, 0.0), Vec3::Y),
            Camera::default(),
        ));
        ctx.world.ecs.spawn((
            Transform::from_xyz(6.0, 12.0, 8.0).looking_at(Vec3::ZERO, Vec3::Y),
            Light {
                kind: LightKind::Directional,
                color: Vec3::new(1.0, 0.97, 0.90),
                intensity: 1.05,
            },
        ));

        // Ground slab
        ctx.world.ecs.spawn((
            Transform::from_xyz(0.0, -0.25, 0.0),
            RigidBody::fixed(),
            Collider::cuboid(14.0, 0.25, 14.0),
            MeshHandle(floor_mesh),
            MaterialHandle(mat_floor),
        ));

        // Load workspace .glb showcase models if present
        let glb_specs = [
            ("machine_gun.glb", Vec3::new(-4.5, 1.8, -1.5), 2.8, 0.55),
            ("steam_turbine.glb", Vec3::new(0.0, 2.0, -3.5), 3.0, 0.45),
            ("sniper_rifle.glb", Vec3::new(4.5, 1.8, -1.5), 3.0, -0.55),
        ];

        for (filename, pos, extent, spin_speed) in glb_specs {
            // Pedestal
            ctx.world.ecs.spawn((
                Transform::from_xyz(pos.x, 0.35, pos.z),
                RigidBody::fixed(),
                Collider::cuboid(1.1, 0.35, 1.1),
                MeshHandle(pedestal_mesh),
                MaterialHandle(mat_pedestal),
            ));

            let p = Path::new(filename);
            if p.exists() {
                match load_gltf_merged(p, Some(extent)) {
                    Ok(cpu_mesh) => {
                        let mesh_h = ctx.renderer.assets.upload_mesh(ctx.device, &cpu_mesh);
                        ctx.world.ecs.spawn((
                            Transform::from_position(pos),
                            Spin(spin_speed),
                            MeshHandle(mesh_h),
                            MaterialHandle(mat_white),
                        ));
                    }
                    Err(e) => eprintln!("Warning: could not load {filename}: {e}"),
                }
            }
        }

        // Falling physics tower in the foreground
        for i in 0..14 {
            let x = ((i % 3) as f32 - 1.0) * 0.95 + ctx.world.rng.range_f32(-0.08, 0.08);
            let z = 1.8 + ((i / 3) % 2) as f32 * 0.95;
            let y = 1.2 + (i as f32) * 1.1;
            let mat = palette_mats[i % palette_mats.len()];
            if i % 4 == 0 {
                ctx.world.ecs.spawn((
                    Transform::from_xyz(x, y, z),
                    RigidBody::dynamic(),
                    Collider::ball(0.45).with_restitution(0.45),
                    Velocity::ZERO,
                    MeshHandle(ball_mesh),
                    MaterialHandle(mat),
                ));
            } else {
                ctx.world.ecs.spawn((
                    Transform::from_xyz(x, y, z),
                    RigidBody::dynamic(),
                    Collider::cuboid(0.45, 0.45, 0.45),
                    Velocity::ZERO,
                    MeshHandle(box_mesh),
                    MaterialHandle(mat),
                ));
            }
        }
    });

    if let Err(e) = app.run() {
        eprintln!("App exited with error: {e}");
    }
}

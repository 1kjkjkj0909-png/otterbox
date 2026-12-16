//! Independent `wgpu` / WGSL renderer decoupled from `approx_core` ECS.
//!
//! Features:
//! - Configurable `RenderConfig` with live switching between `TexelSplatting` and `StandardForward`.
//! - Optimized Texel Splatting pipeline (frustum-culled cubemap capture -> compute compaction -> `draw_indirect`).
//! - Stylized lighting (`Flat`, `Cel`, `QuantizedPbr`), depth+normal outlines, Bayer dithering, palette quantization.
//! - Built-in `glTF / GLB` mesh loader & WGSL hot-reload watcher.
//! - Extensible `RenderPassNode` API for custom user/plugin GPU passes.

pub mod assets;
pub mod config;
pub mod graph;
pub mod renderer;
pub mod shaders;

pub use assets::{load_gltf_merged, CpuMesh, GpuAssets, GpuMesh, MaterialData, Vertex};
pub use config::{LightingMode, PalettePreset, RenderConfig, RenderMode, RenderStats, SkyConfig, SkyPreset};
pub use graph::{RenderPassContext, RenderPassNode};
pub use renderer::ApproxRenderer;
pub use shaders::ShaderHotReloader;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn procedural_meshes_have_valid_indices() {
        let cube = CpuMesh::cuboid(0.5, 0.5, 0.5);
        assert_eq!(cube.vertices.len(), 24);
        assert_eq!(cube.indices.len(), 36);

        let sphere = CpuMesh::sphere(1.0, 8, 12);
        let cyl = CpuMesh::cylinder(0.6, 0.4, 16);
        let cap = CpuMesh::capsule_y(0.5, 0.35, 5, 16);
        let plane = CpuMesh::plane(5.0);
        assert_eq!(plane.indices.len(), 6);

        // Verify valid indices & outward CCW triangle winding on ALL closed procedural meshes
        for mesh in [&cube, &sphere, &cyl, &cap] {
            assert!(!mesh.vertices.is_empty());
            for &idx in &mesh.indices {
                assert!((idx as usize) < mesh.vertices.len());
            }
            for tri in mesh.indices.as_chunks::<3>().0 {
                let p0 = glam::Vec3::from_array(mesh.vertices[tri[0] as usize].position);
                let p1 = glam::Vec3::from_array(mesh.vertices[tri[1] as usize].position);
                let p2 = glam::Vec3::from_array(mesh.vertices[tri[2] as usize].position);
                let face_n = (p1 - p0).cross(p2 - p0);
                if face_n.length_squared() > 1e-8 {
                    let centroid = (p0 + p1 + p2) / 3.0;
                    assert!(
                        face_n.dot(centroid) > 0.0,
                        "Triangle winding must be outward CCW"
                    );
                }
            }
        }
    }

    #[test]
    fn workspace_glb_models_load_cleanly_if_present() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        for file in ["machine_gun.glb", "sniper_rifle.glb", "steam_turbine.glb"] {
            let p = root.join(file);
            if p.exists() {
                let mesh = load_gltf_merged(&p, Some(2.0)).expect("GLB should load cleanly");
                assert!(!mesh.vertices.is_empty(), "{file} had no vertices");
                assert!(!mesh.indices.is_empty(), "{file} had no indices");
            }
        }
    }

    #[test]
    fn gpu_offscreen_render_validates_all_shaders_and_texel_splatting() {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let Some(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        })) else {
            // Skip gracefully on CI environments without a GPU adapter
            return;
        };
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("approx_test_device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .expect("create test wgpu device");

        device.push_error_scope(wgpu::ErrorFilter::Validation);

        let format = wgpu::TextureFormat::Bgra8UnormSrgb;
        let mut renderer = ApproxRenderer::new(&device, format, 320, 240, 128);
        let mesh = renderer
            .assets
            .upload_mesh(&device, &CpuMesh::cuboid(0.5, 0.5, 0.5));
        let mat = renderer
            .assets
            .add_material(MaterialData::color(0.9, 0.4, 0.2));

        let mut snap = approx_core::RenderSnapshot::default();
        snap.instances.push(approx_core::RenderInstance {
            mesh,
            material: mat,
            prev_model: glam::Mat4::IDENTITY,
            curr_model: glam::Mat4::IDENTITY,
            error_offset: glam::Vec3::ZERO,
        });
        snap.debug_lines.push(approx_core::DebugLine {
            start: glam::Vec3::ZERO,
            end: glam::Vec3::Y * 2.0,
            color: [0.0, 1.0, 0.0, 1.0],
        });

        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("approx_offscreen_target"),
            size: wgpu::Extent3d {
                width: 320,
                height: 240,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());

        for mode in [RenderMode::TexelSplatting, RenderMode::StandardForward] {
            let cfg = RenderConfig {
                mode,
                cubemap_resolution: 128,
                palette: PalettePreset::Pico8,
                ..Default::default()
            };
            let mut encoder = device.create_command_encoder(&Default::default());
            renderer.render_to_view(&device, &queue, &mut encoder, &view, &snap, &cfg);
            queue.submit(std::iter::once(encoder.finish()));
            device.poll(wgpu::Maintain::Wait);
        }

        let validation_err = pollster::block_on(device.pop_error_scope());
        assert!(
            validation_err.is_none(),
            "wgpu validation error during offscreen render: {validation_err:?}"
        );
    }
}

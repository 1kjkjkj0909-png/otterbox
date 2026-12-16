use crate::assets::{GpuAssets, Vertex};
use crate::config::{RenderConfig, RenderMode, RenderStats};
use crate::graph::{RenderPassContext, RenderPassNode};
use crate::shaders::{
    ShaderHotReloader, DEBUG_LINES_WGSL, GBUFFER_WGSL, POST_BLOOM_WGSL, SHADOW_WGSL, SKY_BG_WGSL,
    SPLAT_COMPACT_WGSL, SPLAT_DRAW_WGSL, STYLIZE_WGSL,
};
use approx_core::{LightKind, RenderSnapshot};
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3, Vec4};
use std::path::Path;

const MAX_OBJECTS: usize = 4096;
const UNIFORM_STRIDE: usize = 256;
const MAX_DEBUG_VERTICES: usize = 32768;
const SHADOW_MAP_RES: u32 = 2048;
const MAX_POINT_LIGHTS: usize = 16;
const HDR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CameraUniform {
    view_proj: [[f32; 4]; 4],
    inv_view_proj: [[f32; 4]; 4],
    camera_pos: [f32; 4],
    _pad: [f32; 28],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ShadowCameraUniform {
    view_proj: [[f32; 4]; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ObjectUniform {
    model: [[f32; 4]; 4],
    normal_mat: [[f32; 4]; 4],
    base_color: [f32; 4],
    material_params: [f32; 4], // x=roughness, y=metallic, z=object_id
    _pad: [f32; 24],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PointLightGpu {
    pos_range: [f32; 4],
    color_intensity: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CompactParamsUniform {
    capture_origin: [f32; 4],
    grid_info: [u32; 4],
    camera_planes: [f32; 4],
    light_dir: [f32; 4],
    light_color: [f32; 4],
    sky_zenith: [f32; 4],
    sky_horizon: [f32; 4],
    sky_ground: [f32; 4],
    outline_color: [f32; 4],
    outline_params: [f32; 4],
    real_view_proj: [[f32; 4]; 4],
    shadow_view_proj: [[f32; 4]; 4],
    inv_view_proj: [[[f32; 4]; 4]; 6],
    palette: [[f32; 4]; 16],
    point_lights: [PointLightGpu; MAX_POINT_LIGHTS],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct DrawIndirectArgs {
    vertex_count: u32,
    instance_count: u32,
    first_vertex: u32,
    first_instance: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct StylizeUniform {
    inv_view_proj: [[f32; 4]; 4],
    shadow_view_proj: [[f32; 4]; 4],
    camera_pos: [f32; 4],
    clear_color: [f32; 4],
    light_dir: [f32; 4],
    light_color: [f32; 4],
    sky_zenith: [f32; 4],
    sky_horizon: [f32; 4],
    sky_ground: [f32; 4],
    outline_color: [f32; 4],
    params: [f32; 4],
    screen_info: [f32; 4],
    extra: [f32; 4],
    palette: [[f32; 4]; 16],
    point_lights: [PointLightGpu; MAX_POINT_LIGHTS],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PostUniform {
    params: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct LineVertex {
    position: [f32; 3],
    color: [f32; 4],
}

impl LineVertex {
    const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<LineVertex>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute {
                offset: 0,
                shader_location: 0,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                offset: 12,
                shader_location: 1,
                format: wgpu::VertexFormat::Float32x4,
            },
        ],
    };
}

struct ScreenGBuffer {
    width: u32,
    height: u32,
    _albedo_tex: wgpu::Texture,
    albedo_view: wgpu::TextureView,
    _normal_tex: wgpu::Texture,
    normal_view: wgpu::TextureView,
    _depth_tex: wgpu::Texture,
    depth_view: wgpu::TextureView,
    _hdr_tex: wgpu::Texture,
    hdr_view: wgpu::TextureView,
    stylize_bg: wgpu::BindGroup,
    post_bg: wgpu::BindGroup,
}

struct CubemapTargets {
    resolution: u32,
    max_splats: u32,
    _albedo_tex: wgpu::Texture,
    albedo_face_views: [wgpu::TextureView; 6],
    _normal_tex: wgpu::Texture,
    normal_face_views: [wgpu::TextureView; 6],
    _depth_tex: wgpu::Texture,
    depth_face_views: [wgpu::TextureView; 6],
    _splat_buffer: wgpu::Buffer,
    compact_bg: wgpu::BindGroup,
    splat_draw_bg: wgpu::BindGroup,
}

/// Independent `wgpu` renderer decoupled from ECS and windowing.
pub struct ApproxRenderer {
    surface_format: wgpu::TextureFormat,
    pub assets: GpuAssets,
    pub stats: RenderStats,
    hot_reloader: ShaderHotReloader,

    // Layouts
    camera_bgl: wgpu::BindGroupLayout,
    shadow_cam_bgl: wgpu::BindGroupLayout,
    object_bgl: wgpu::BindGroupLayout,
    compact_bgl: wgpu::BindGroupLayout,
    splat_read_bgl: wgpu::BindGroupLayout,
    sky_bgl: wgpu::BindGroupLayout,
    stylize_bgl: wgpu::BindGroupLayout,
    post_bgl: wgpu::BindGroupLayout,

    // Pipelines
    shadow_pipeline: wgpu::RenderPipeline,
    gbuffer_pipeline: wgpu::RenderPipeline,
    compact_pipeline: wgpu::ComputePipeline,
    sky_bg_pipeline: wgpu::RenderPipeline,
    splat_draw_pipeline: wgpu::RenderPipeline,
    stylize_pipeline: wgpu::RenderPipeline,
    post_bloom_pipeline: wgpu::RenderPipeline,
    debug_line_pipeline: wgpu::RenderPipeline,

    // Uniform / storage buffers
    camera_buffer: wgpu::Buffer,
    camera_bg: wgpu::BindGroup,
    shadow_cam_buffer: wgpu::Buffer,
    shadow_cam_bg: wgpu::BindGroup,
    object_buffer: wgpu::Buffer,
    object_bg: wgpu::BindGroup,
    compact_params_buffer: wgpu::Buffer,
    indirect_buffer: wgpu::Buffer,
    stylize_buffer: wgpu::Buffer,
    post_buffer: wgpu::Buffer,
    linear_sampler: wgpu::Sampler,
    sky_bg: wgpu::BindGroup,
    debug_line_buffer: wgpu::Buffer,

    // Shadow map (2048x2048 Depth32Float)
    _shadow_tex: wgpu::Texture,
    shadow_view: wgpu::TextureView,

    // Render targets
    screen: ScreenGBuffer,
    cubemap: CubemapTargets,

    // Extensible custom passes
    custom_passes: Vec<Box<dyn RenderPassNode>>,

    // Reused CPU scratch buffers
    object_staging: Vec<ObjectUniform>,
    line_staging: Vec<LineVertex>,
}

impl ApproxRenderer {
    pub fn new(
        device: &wgpu::Device,
        surface_format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        initial_cubemap_res: u32,
    ) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let cubemap_res = initial_cubemap_res.clamp(64, 512);

        let camera_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("approx_camera_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(
                        std::mem::size_of::<CameraUniform>() as u64,
                    ),
                },
                count: None,
            }],
        });

        let shadow_cam_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("approx_shadow_cam_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let object_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("approx_object_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(
                        std::mem::size_of::<ObjectUniform>() as u64,
                    ),
                },
                count: None,
            }],
        });

        let compact_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("approx_compact_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let splat_read_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("approx_splat_read_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let sky_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("approx_sky_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let stylize_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("approx_stylize_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let post_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("approx_post_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        // Shadow map texture (2048x2048)
        let shadow_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("approx_shadow_map"),
            size: wgpu::Extent3d {
                width: SHADOW_MAP_RES,
                height: SHADOW_MAP_RES,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let shadow_view = shadow_tex.create_view(&Default::default());

        // Buffers
        let camera_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("approx_camera_ub"),
            size: (7 * UNIFORM_STRIDE) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let camera_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("approx_camera_bg"),
            layout: &camera_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &camera_buffer,
                    offset: 0,
                    size: wgpu::BufferSize::new(std::mem::size_of::<CameraUniform>() as u64),
                }),
            }],
        });

        let shadow_cam_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("approx_shadow_cam_ub"),
            size: std::mem::size_of::<ShadowCameraUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shadow_cam_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("approx_shadow_cam_bg"),
            layout: &shadow_cam_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: shadow_cam_buffer.as_entire_binding(),
            }],
        });

        let object_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("approx_object_ub"),
            size: (MAX_OBJECTS * UNIFORM_STRIDE) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let object_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("approx_object_bg"),
            layout: &object_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &object_buffer,
                    offset: 0,
                    size: wgpu::BufferSize::new(std::mem::size_of::<ObjectUniform>() as u64),
                }),
            }],
        });

        let compact_params_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("approx_compact_params_ub"),
            size: std::mem::size_of::<CompactParamsUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let indirect_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("approx_splat_indirect_buf"),
            size: std::mem::size_of::<DrawIndirectArgs>() as u64,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::INDIRECT
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let stylize_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("approx_stylize_ub"),
            size: std::mem::size_of::<StylizeUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let post_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("approx_post_ub"),
            size: std::mem::size_of::<PostUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("approx_linear_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        let sky_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("approx_sky_bg"),
            layout: &sky_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: stylize_buffer.as_entire_binding(),
            }],
        });

        let debug_line_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("approx_debug_lines_vb"),
            size: (MAX_DEBUG_VERTICES * std::mem::size_of::<LineVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // Pipelines
        let shadow_pipeline =
            Self::create_shadow_pipeline(device, &shadow_cam_bgl, &object_bgl, SHADOW_WGSL);
        let gbuffer_pipeline =
            Self::create_gbuffer_pipeline(device, &camera_bgl, &object_bgl, GBUFFER_WGSL);
        let compact_pipeline =
            Self::create_compact_pipeline(device, &compact_bgl, SPLAT_COMPACT_WGSL);
        let sky_bg_pipeline =
            Self::create_sky_bg_pipeline(device, &sky_bgl, HDR_FORMAT, SKY_BG_WGSL);
        let splat_draw_pipeline = Self::create_splat_draw_pipeline(
            device,
            &camera_bgl,
            &splat_read_bgl,
            HDR_FORMAT,
            SPLAT_DRAW_WGSL,
        );
        let stylize_pipeline =
            Self::create_stylize_pipeline(device, &stylize_bgl, HDR_FORMAT, STYLIZE_WGSL);
        let post_bloom_pipeline =
            Self::create_post_bloom_pipeline(device, &post_bgl, surface_format, POST_BLOOM_WGSL);
        let debug_line_pipeline = Self::create_debug_line_pipeline(
            device,
            &camera_bgl,
            surface_format,
            DEBUG_LINES_WGSL,
        );

        let screen = Self::create_screen_gbuffer(
            device,
            &stylize_bgl,
            &post_bgl,
            &stylize_buffer,
            &post_buffer,
            &linear_sampler,
            &shadow_view,
            width,
            height,
        );
        let cubemap = Self::create_cubemap_targets(
            device,
            &compact_bgl,
            &splat_read_bgl,
            &compact_params_buffer,
            &indirect_buffer,
            &shadow_view,
            cubemap_res,
        );

        Self {
            surface_format,
            assets: GpuAssets::new(),
            stats: RenderStats::default(),
            hot_reloader: ShaderHotReloader::new(),
            camera_bgl,
            shadow_cam_bgl,
            object_bgl,
            compact_bgl,
            splat_read_bgl,
            sky_bgl,
            stylize_bgl,
            post_bgl,
            shadow_pipeline,
            gbuffer_pipeline,
            compact_pipeline,
            sky_bg_pipeline,
            splat_draw_pipeline,
            stylize_pipeline,
            post_bloom_pipeline,
            debug_line_pipeline,
            camera_buffer,
            camera_bg,
            shadow_cam_buffer,
            shadow_cam_bg,
            object_buffer,
            object_bg,
            compact_params_buffer,
            indirect_buffer,
            stylize_buffer,
            post_buffer,
            linear_sampler,
            sky_bg,
            debug_line_buffer,
            _shadow_tex: shadow_tex,
            shadow_view,
            screen,
            cubemap,
            custom_passes: Vec::new(),
            object_staging: Vec::with_capacity(256),
            line_staging: Vec::with_capacity(1024),
        }
    }

    pub fn add_custom_pass(&mut self, pass: Box<dyn RenderPassNode>) {
        self.custom_passes.push(pass);
    }

    #[cfg(feature = "hot-reload")]
    pub fn watch_shader_dir(&mut self, dir: impl AsRef<Path>) -> Result<(), String> {
        self.hot_reloader.watch_dir(dir.as_ref().to_path_buf())
    }

    pub fn poll_hot_reload(&mut self, device: &wgpu::Device) {
        for (name, src) in self.hot_reloader.poll_changed() {
            device.push_error_scope(wgpu::ErrorFilter::Validation);
            match name.as_str() {
                "shadow.wgsl" => {
                    let p = Self::create_shadow_pipeline(
                        device,
                        &self.shadow_cam_bgl,
                        &self.object_bgl,
                        &src,
                    );
                    if pollster::block_on(device.pop_error_scope()).is_none() {
                        self.shadow_pipeline = p;
                    }
                }
                "gbuffer.wgsl" => {
                    let p = Self::create_gbuffer_pipeline(
                        device,
                        &self.camera_bgl,
                        &self.object_bgl,
                        &src,
                    );
                    if pollster::block_on(device.pop_error_scope()).is_none() {
                        self.gbuffer_pipeline = p;
                    }
                }
                "splat_compact.wgsl" => {
                    let p = Self::create_compact_pipeline(device, &self.compact_bgl, &src);
                    if pollster::block_on(device.pop_error_scope()).is_none() {
                        self.compact_pipeline = p;
                    }
                }
                "splat_draw.wgsl" => {
                    let p = Self::create_splat_draw_pipeline(
                        device,
                        &self.camera_bgl,
                        &self.splat_read_bgl,
                        HDR_FORMAT,
                        &src,
                    );
                    if pollster::block_on(device.pop_error_scope()).is_none() {
                        self.splat_draw_pipeline = p;
                    }
                }
                "stylize.wgsl" => {
                    let p = Self::create_stylize_pipeline(
                        device,
                        &self.stylize_bgl,
                        HDR_FORMAT,
                        &src,
                    );
                    if pollster::block_on(device.pop_error_scope()).is_none() {
                        self.stylize_pipeline = p;
                    }
                }
                "sky_bg.wgsl" => {
                    let p = Self::create_sky_bg_pipeline(
                        device,
                        &self.sky_bgl,
                        HDR_FORMAT,
                        &src,
                    );
                    if pollster::block_on(device.pop_error_scope()).is_none() {
                        self.sky_bg_pipeline = p;
                    }
                }
                "post_bloom.wgsl" => {
                    let p = Self::create_post_bloom_pipeline(
                        device,
                        &self.post_bgl,
                        self.surface_format,
                        &src,
                    );
                    if pollster::block_on(device.pop_error_scope()).is_none() {
                        self.post_bloom_pipeline = p;
                    }
                }
                _ => {
                    let _ = pollster::block_on(device.pop_error_scope());
                }
            }
        }
    }

    pub fn resize(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        let w = width.max(1);
        let h = height.max(1);
        if self.screen.width != w || self.screen.height != h {
            self.screen = Self::create_screen_gbuffer(
                device,
                &self.stylize_bgl,
                &self.post_bgl,
                &self.stylize_buffer,
                &self.post_buffer,
                &self.linear_sampler,
                &self.shadow_view,
                w,
                h,
            );
        }
    }

    /// Renders a complete frame from `snapshot` + `config` into `target_view`.
    pub fn render_to_view(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        snapshot: &RenderSnapshot,
        config: &RenderConfig,
    ) {
        self.poll_hot_reload(device);

        let desired_res = config.cubemap_resolution.clamp(64, 512);
        if self.cubemap.resolution != desired_res {
            self.cubemap = Self::create_cubemap_targets(
                device,
                &self.compact_bgl,
                &self.splat_read_bgl,
                &self.compact_params_buffer,
                &self.indirect_buffer,
                &self.shadow_view,
                desired_res,
            );
        }

        let aspect = self.screen.width as f32 / self.screen.height as f32;
        let alpha = snapshot.alpha.clamp(0.0, 1.0);
        let cam_tf = snapshot.camera.interpolated_transform(alpha);
        let cam_pos = cam_tf.position;
        let cam_forward = (cam_tf.rotation * Vec3::NEG_Z).normalize_or_zero();
        let cam_up = (cam_tf.rotation * Vec3::Y).normalize_or_zero();

        let view = Mat4::look_to_rh(cam_pos, cam_forward, cam_up);
        let proj = Mat4::perspective_rh(
            snapshot.camera.fov_y_rad,
            aspect,
            snapshot.camera.near,
            snapshot.camera.far,
        );
        let view_proj = proj * view;
        let inv_view_proj = view_proj.inverse();

        // Determine sun direction & color (SkyConfig drives sun when enabled; falls back to ECS Directional light)
        let (sun_dir, sun_color, sun_intensity) = if config.sky.enabled {
            (
                config.sky.sun_direction(),
                Vec3::from_array(config.sky.sun_color),
                config.sky.sun_intensity,
            )
        } else {
            snapshot
                .lights
                .iter()
                .find(|l| matches!(l.kind, LightKind::Directional))
                .map(|l| ((-l.direction).normalize_or_zero(), l.color, l.intensity))
                .unwrap_or((Vec3::new(0.45, 0.82, 0.35).normalize(), Vec3::ONE, 1.0))
        };

        // Gather up to 16 dynamic ECS Point Lights
        let mut point_lights = [PointLightGpu::zeroed(); MAX_POINT_LIGHTS];
        let mut pl_count = 0usize;
        for l in &snapshot.lights {
            if let LightKind::Point { range } = l.kind {
                if pl_count < MAX_POINT_LIGHTS {
                    point_lights[pl_count] = PointLightGpu {
                        pos_range: [l.position.x, l.position.y, l.position.z, range.max(0.5)],
                        color_intensity: [l.color.x, l.color.y, l.color.z, l.intensity],
                    };
                    pl_count += 1;
                }
            }
        }

        // Build light-space texel-snapped orthographic shadow camera with FIXED light-space Z=0
        // (zero shadow depth drift or cube-side shadow shimmer when walking in any direction!).
        let shadow_dir = if sun_dir.y > 0.08 {
            sun_dir
        } else {
            Vec3::new(sun_dir.x, 0.2, sun_dir.z).normalize()
        };
        let shadow_up = if shadow_dir.y.abs() > 0.95 {
            Vec3::Z
        } else {
            Vec3::Y
        };
        let shadow_basis = Mat4::look_to_rh(Vec3::ZERO, -shadow_dir, shadow_up);
        let cam_ls = shadow_basis.transform_point3(cam_pos);
        let shadow_half = 26.0_f32;
        let shadow_texel_world = (shadow_half * 2.0) / SHADOW_MAP_RES as f32;
        let snapped_ls = Vec3::new(
            (cam_ls.x / shadow_texel_world).floor() * shadow_texel_world,
            (cam_ls.y / shadow_texel_world).floor() * shadow_texel_world,
            0.0,
        );
        let shadow_center = shadow_basis.inverse().transform_point3(snapped_ls);
        let shadow_eye = shadow_center + shadow_dir * 70.0;
        let shadow_view = Mat4::look_at_rh(shadow_eye, shadow_center, shadow_up);
        let shadow_proj = Mat4::orthographic_rh(
            -shadow_half,
            shadow_half,
            -shadow_half,
            shadow_half,
            2.0,
            140.0,
        );
        let shadow_view_proj = shadow_proj * shadow_view;
        queue.write_buffer(
            &self.shadow_cam_buffer,
            0,
            bytemuck::bytes_of(&ShadowCameraUniform {
                view_proj: shadow_view_proj.to_cols_array_2d(),
            }),
        );

        // Cubemap probe origin: exact camera position when `grid_snap_size <= 0.001`
        // (zero parallax disocclusion / hollow cube faces!), or world-grid snapped if requested.
        let mut snapped_origin = if config.grid_snap_size > 0.001 {
            let snap = config.grid_snap_size;
            (cam_pos / snap).round() * snap
        } else {
            cam_pos
        };
        if config.grid_snap_size > 0.001 && cam_pos.y > 0.2 {
            snapped_origin.y = snapped_origin.y.max(0.35);
        }

        let cube_proj = Mat4::perspective_rh(
            std::f32::consts::FRAC_PI_2,
            1.0,
            snapshot.camera.near,
            snapshot.camera.far,
        );
        let face_dirs: [(Vec3, Vec3); 6] = [
            (Vec3::X, Vec3::Y),
            (Vec3::NEG_X, Vec3::Y),
            (Vec3::Y, Vec3::NEG_Z),
            (Vec3::NEG_Y, Vec3::Z),
            (Vec3::Z, Vec3::Y),
            (Vec3::NEG_Z, Vec3::Y),
        ];

        let mut cameras = [CameraUniform::zeroed(); 7];
        cameras[0] = CameraUniform {
            view_proj: view_proj.to_cols_array_2d(),
            inv_view_proj: inv_view_proj.to_cols_array_2d(),
            camera_pos: [cam_pos.x, cam_pos.y, cam_pos.z, 1.0],
            _pad: [0.0; 28],
        };

        let frustum_corners = [
            Vec4::new(-1.0, -1.0, 1.0, 1.0),
            Vec4::new(1.0, -1.0, 1.0, 1.0),
            Vec4::new(1.0, 1.0, 1.0, 1.0),
            Vec4::new(-1.0, 1.0, 1.0, 1.0),
        ]
        .map(|ndc| {
            let w = inv_view_proj * ndc;
            (w.truncate() / w.w - cam_pos).normalize_or_zero()
        });

        let mut cube_inv_vp = [[[0.0f32; 4]; 4]; 6];
        let mut face_mask = 0u32;
        let mut visible_faces = 0u32;

        for (i, &(dir, up)) in face_dirs.iter().enumerate() {
            let fv = Mat4::look_to_rh(snapped_origin, dir, up);
            let fvp = cube_proj * fv;
            let finv = fvp.inverse();
            cube_inv_vp[i] = finv.to_cols_array_2d();
            cameras[i + 1] = CameraUniform {
                view_proj: fvp.to_cols_array_2d(),
                inv_view_proj: finv.to_cols_array_2d(),
                camera_pos: [snapped_origin.x, snapped_origin.y, snapped_origin.z, 1.0],
                _pad: [0.0; 28],
            };

            let any_corner_in_face_hemi = frustum_corners.iter().any(|r| r.dot(dir) > -0.25);
            if any_corner_in_face_hemi || cam_forward.dot(dir) > -0.35 {
                face_mask |= 1u32 << i;
                visible_faces += 1;
            }
        }
        if face_mask == 0 {
            face_mask = 0b11_1111;
            visible_faces = 6;
        }
        queue.write_buffer(&self.camera_buffer, 0, bytemuck::cast_slice(&cameras));

        // Upload interpolated object uniforms
        self.object_staging.clear();
        let draw_count = snapshot.instances.len().min(MAX_OBJECTS);
        for (idx, inst) in snapshot.instances.iter().take(draw_count).enumerate() {
            let (ps, pr, pt) = inst.prev_model.to_scale_rotation_translation();
            let (cs, cr, ct) = inst.curr_model.to_scale_rotation_translation();
            let pos = pt.lerp(ct, alpha) + inst.error_offset;
            let rot = pr.slerp(cr, alpha);
            let scale = ps.lerp(cs, alpha);
            let model = Mat4::from_scale_rotation_translation(scale, rot, pos);
            let normal_mat = model.inverse().transpose();
            let mat = self.assets.get_material(inst.material);

            self.object_staging.push(ObjectUniform {
                model: model.to_cols_array_2d(),
                normal_mat: normal_mat.to_cols_array_2d(),
                base_color: mat.base_color,
                material_params: [mat.roughness, mat.metallic, (idx + 1) as f32, 0.0],
                _pad: [0.0; 24],
            });
        }
        if !self.object_staging.is_empty() {
            queue.write_buffer(
                &self.object_buffer,
                0,
                bytemuck::cast_slice(&self.object_staging),
            );
        }

        self.stats.instances_drawn = draw_count as u32;
        self.stats.visible_cubemap_faces = if config.mode == RenderMode::TexelSplatting {
            visible_faces
        } else {
            0
        };

        // Pass 0: Directional Sun Shadow Map (2048x2048)
        if config.shadows_enabled && draw_count > 0 {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("approx_shadow_pass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                occlusion_query_set: None,
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.shadow_pipeline);
            pass.set_bind_group(0, &self.shadow_cam_bg, &[]);
            for (i, inst) in snapshot.instances.iter().take(draw_count).enumerate() {
                if let Some(mesh) = self.assets.get_mesh(inst.mesh) {
                    let offset = (i * UNIFORM_STRIDE) as u32;
                    pass.set_bind_group(1, &self.object_bg, &[offset]);
                    pass.set_vertex_buffer(0, mesh.vertex_buffer.slice(..));
                    pass.set_index_buffer(mesh.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..mesh.index_count, 0, 0..1);
                }
            }
        }

        let (pal_count, pal_colors) = config.palette.colors_linear();

        let stylize_uniform = StylizeUniform {
            inv_view_proj: inv_view_proj.to_cols_array_2d(),
            shadow_view_proj: shadow_view_proj.to_cols_array_2d(),
            camera_pos: [cam_pos.x, cam_pos.y, cam_pos.z, 1.0],
            clear_color: [
                config.clear_color[0],
                config.clear_color[1],
                config.clear_color[2],
                if config.show_grid { 1.0 } else { 0.0 },
            ],
            light_dir: [sun_dir.x, sun_dir.y, sun_dir.z, sun_intensity],
            light_color: [
                sun_color.x,
                sun_color.y,
                sun_color.z,
                config.lighting_mode as u32 as f32,
            ],
            sky_zenith: [
                config.sky.zenith_color[0],
                config.sky.zenith_color[1],
                config.sky.zenith_color[2],
                config.sky.sky_light_intensity,
            ],
            sky_horizon: [
                config.sky.horizon_color[0],
                config.sky.horizon_color[1],
                config.sky.horizon_color[2],
                config.sky.fog_density,
            ],
            sky_ground: [
                config.sky.ground_color[0],
                config.sky.ground_color[1],
                config.sky.ground_color[2],
                pl_count as f32,
            ],
            outline_color: [
                config.outline_color[0],
                config.outline_color[1],
                config.outline_color[2],
                if config.outline_enabled { 1.0 } else { 0.0 },
            ],
            params: [
                config.shading_bands.max(1) as f32,
                config.outline_depth_threshold,
                config.outline_normal_threshold,
                config.dithering_strength,
            ],
            screen_info: [
                self.screen.width as f32,
                self.screen.height as f32,
                pal_count as f32,
                snapshot.camera.near,
            ],
            extra: [
                snapshot.camera.far,
                if config.sky.enabled { 1.0 } else { 0.0 },
                if config.shadows_enabled { 1.0 } else { 0.0 },
                SHADOW_MAP_RES as f32,
            ],
            palette: pal_colors,
            point_lights,
        };
        queue.write_buffer(&self.stylize_buffer, 0, bytemuck::bytes_of(&stylize_uniform));

        match config.mode {
            RenderMode::StandardForward => {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("approx_forward_gbuffer_pass"),
                    color_attachments: &[
                        Some(wgpu::RenderPassColorAttachment {
                            view: &self.screen.albedo_view,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                                store: wgpu::StoreOp::Store,
                            },
                        }),
                        Some(wgpu::RenderPassColorAttachment {
                            view: &self.screen.normal_view,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                                store: wgpu::StoreOp::Store,
                            },
                        }),
                    ],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &self.screen.depth_view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    occlusion_query_set: None,
                    timestamp_writes: None,
                });

                pass.set_pipeline(&self.gbuffer_pipeline);
                pass.set_bind_group(0, &self.camera_bg, &[0]);
                for (i, inst) in snapshot.instances.iter().take(draw_count).enumerate() {
                    if let Some(mesh) = self.assets.get_mesh(inst.mesh) {
                        let offset = (i * UNIFORM_STRIDE) as u32;
                        pass.set_bind_group(1, &self.object_bg, &[offset]);
                        pass.set_vertex_buffer(0, mesh.vertex_buffer.slice(..));
                        pass.set_index_buffer(mesh.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                        pass.draw_indexed(0..mesh.index_count, 0, 0..1);
                    }
                }
                drop(pass);

                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("approx_stylize_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.screen.hdr_view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    occlusion_query_set: None,
                    timestamp_writes: None,
                });
                pass.set_pipeline(&self.stylize_pipeline);
                pass.set_bind_group(0, &self.screen.stylize_bg, &[]);
                pass.draw(0..3, 0..1);
            }

            RenderMode::TexelSplatting => {
                // Pass 1: Cubemap Capture (visible faces only)
                for face in 0..6usize {
                    if (face_mask & (1u32 << face)) == 0 {
                        continue;
                    }
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("approx_cubemap_face_pass"),
                        color_attachments: &[
                            Some(wgpu::RenderPassColorAttachment {
                                view: &self.cubemap.albedo_face_views[face],
                                resolve_target: None,
                                ops: wgpu::Operations {
                                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                                    store: wgpu::StoreOp::Store,
                                },
                            }),
                            Some(wgpu::RenderPassColorAttachment {
                                view: &self.cubemap.normal_face_views[face],
                                resolve_target: None,
                                ops: wgpu::Operations {
                                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                                    store: wgpu::StoreOp::Store,
                                },
                            }),
                        ],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view: &self.cubemap.depth_face_views[face],
                            depth_ops: Some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(1.0),
                                store: wgpu::StoreOp::Store,
                            }),
                            stencil_ops: None,
                        }),
                        occlusion_query_set: None,
                        timestamp_writes: None,
                    });

                    pass.set_pipeline(&self.gbuffer_pipeline);
                    let cam_offset = ((face + 1) * UNIFORM_STRIDE) as u32;
                    pass.set_bind_group(0, &self.camera_bg, &[cam_offset]);
                    for (i, inst) in snapshot.instances.iter().take(draw_count).enumerate() {
                        if let Some(mesh) = self.assets.get_mesh(inst.mesh) {
                            let obj_offset = (i * UNIFORM_STRIDE) as u32;
                            pass.set_bind_group(1, &self.object_bg, &[obj_offset]);
                            pass.set_vertex_buffer(0, mesh.vertex_buffer.slice(..));
                            pass.set_index_buffer(
                                mesh.index_buffer.slice(..),
                                wgpu::IndexFormat::Uint32,
                            );
                            pass.draw_indexed(0..mesh.index_count, 0, 0..1);
                        }
                    }
                }

                // Pass 2A: Cubemap-Space OKLab Lighting + 3x3 PCF Shadows + Contact AO + Clean Planar Splats
                let flags = (if config.surface_align_splats { 1u32 } else { 0 })
                    | (if config.shadows_enabled { 2u32 } else { 0 })
                    | (if config.sky.enabled { 4u32 } else { 0 })
                    | (if config.oklab_posterize { 8u32 } else { 0 });

                let compact_params = CompactParamsUniform {
                    capture_origin: [
                        snapped_origin.x,
                        snapped_origin.y,
                        snapped_origin.z,
                        config.splat_scale.clamp(0.8, 2.5),
                    ],
                    grid_info: [
                        self.cubemap.resolution,
                        self.cubemap.max_splats,
                        face_mask,
                        flags,
                    ],
                    camera_planes: [
                        snapshot.camera.near,
                        snapshot.camera.far,
                        pal_count as f32,
                        config.lighting_mode as u32 as f32,
                    ],
                    light_dir: [sun_dir.x, sun_dir.y, sun_dir.z, sun_intensity],
                    light_color: [
                        sun_color.x,
                        sun_color.y,
                        sun_color.z,
                        config.shading_bands.max(1) as f32,
                    ],
                    sky_zenith: [
                        config.sky.zenith_color[0],
                        config.sky.zenith_color[1],
                        config.sky.zenith_color[2],
                        config.sky.sky_light_intensity,
                    ],
                    sky_horizon: [
                        config.sky.horizon_color[0],
                        config.sky.horizon_color[1],
                        config.sky.horizon_color[2],
                        config.sky.fog_density,
                    ],
                    sky_ground: [
                        config.sky.ground_color[0],
                        config.sky.ground_color[1],
                        config.sky.ground_color[2],
                        pl_count as f32,
                    ],
                    outline_color: [
                        config.outline_color[0],
                        config.outline_color[1],
                        config.outline_color[2],
                        if config.outline_enabled { 1.0 } else { 0.0 },
                    ],
                    outline_params: [
                        config.outline_depth_threshold,
                        config.outline_normal_threshold,
                        config.dithering_strength,
                        SHADOW_MAP_RES as f32,
                    ],
                    real_view_proj: view_proj.to_cols_array_2d(),
                    shadow_view_proj: shadow_view_proj.to_cols_array_2d(),
                    inv_view_proj: cube_inv_vp,
                    palette: pal_colors,
                    point_lights,
                };
                queue.write_buffer(
                    &self.compact_params_buffer,
                    0,
                    bytemuck::bytes_of(&compact_params),
                );
                let reset_indirect = DrawIndirectArgs {
                    vertex_count: 6,
                    instance_count: 0,
                    first_vertex: 0,
                    first_instance: 0,
                };
                queue.write_buffer(
                    &self.indirect_buffer,
                    0,
                    bytemuck::bytes_of(&reset_indirect),
                );

                {
                    let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                        label: Some("approx_splat_compact_pass"),
                        timestamp_writes: None,
                    });
                    cpass.set_pipeline(&self.compact_pipeline);
                    cpass.set_bind_group(0, &self.cubemap.compact_bg, &[]);
                    let wg = self.cubemap.resolution.div_ceil(8);
                    cpass.dispatch_workgroups(wg, wg, 6);
                }

                // Pass 2B: Procedural Atmospheric Sky Dome + World Grid into HDR buffer
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("approx_sky_bg_pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &self.screen.hdr_view,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        occlusion_query_set: None,
                        timestamp_writes: None,
                    });
                    pass.set_pipeline(&self.sky_bg_pipeline);
                    pass.set_bind_group(0, &self.sky_bg, &[]);
                    pass.draw(0..3, 0..1);
                }

                // Pass 2C: Direct Indirect World-Space Texel Splatting into HDR buffer
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("approx_splat_draw_pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &self.screen.hdr_view,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Load,
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view: &self.screen.depth_view,
                            depth_ops: Some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(1.0),
                                store: wgpu::StoreOp::Store,
                            }),
                            stencil_ops: None,
                        }),
                        occlusion_query_set: None,
                        timestamp_writes: None,
                    });

                    pass.set_pipeline(&self.splat_draw_pipeline);
                    pass.set_bind_group(0, &self.camera_bg, &[0]);
                    pass.set_bind_group(1, &self.cubemap.splat_draw_bg, &[]);
                    pass.draw_indirect(&self.indirect_buffer, 0);
                }
            }
        }

        // Pass 3: Soft HDR Bloom + ACES Filmic Composite onto swapchain target
        let post_uniform = PostUniform {
            params: [
                if config.sky.enabled || draw_count > 0 {
                    config.bloom_intensity.clamp(0.0, 1.5)
                } else {
                    0.0
                },
                0.96,
                1.0 / self.screen.width as f32,
                1.0 / self.screen.height as f32,
            ],
        };
        queue.write_buffer(&self.post_buffer, 0, bytemuck::bytes_of(&post_uniform));
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("approx_post_bloom_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.post_bloom_pipeline);
            pass.set_bind_group(0, &self.screen.post_bg, &[]);
            pass.draw(0..3, 0..1);
        }

        // Pass 4: Crisp Debug Line Overlay
        self.stats.debug_lines_drawn = 0;
        if config.show_debug_lines && !snapshot.debug_lines.is_empty() {
            self.line_staging.clear();
            let max_lines = MAX_DEBUG_VERTICES / 2;
            for line in snapshot.debug_lines.iter().take(max_lines) {
                self.line_staging.push(LineVertex {
                    position: line.start.to_array(),
                    color: line.color,
                });
                self.line_staging.push(LineVertex {
                    position: line.end.to_array(),
                    color: line.color,
                });
            }
            if !self.line_staging.is_empty() {
                self.stats.debug_lines_drawn = (self.line_staging.len() / 2) as u32;
                queue.write_buffer(
                    &self.debug_line_buffer,
                    0,
                    bytemuck::cast_slice(&self.line_staging),
                );
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("approx_debug_lines_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target_view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &self.screen.depth_view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    occlusion_query_set: None,
                    timestamp_writes: None,
                });
                pass.set_pipeline(&self.debug_line_pipeline);
                pass.set_bind_group(0, &self.camera_bg, &[0]);
                pass.set_vertex_buffer(0, self.debug_line_buffer.slice(..));
                pass.draw(0..self.line_staging.len() as u32, 0..1);
            }
        }

        // Pass 5+: User / Plugin custom RenderPassNodes
        if !self.custom_passes.is_empty() {
            let ctx = RenderPassContext {
                device,
                queue,
                assets: &self.assets,
                snapshot,
                config,
                target_view,
                depth_view: &self.screen.depth_view,
                width: self.screen.width,
                height: self.screen.height,
            };
            for node in &mut self.custom_passes {
                if node.enabled(config) {
                    node.execute(encoder, &ctx);
                }
            }
        }
    }

    fn create_shadow_pipeline(
        device: &wgpu::Device,
        shadow_cam_bgl: &wgpu::BindGroupLayout,
        object_bgl: &wgpu::BindGroupLayout,
        wgsl: &str,
    ) -> wgpu::RenderPipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("approx_shadow_shader"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("approx_shadow_layout"),
            bind_group_layouts: &[shadow_cam_bgl, object_bgl],
            push_constant_ranges: &[],
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("approx_shadow_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[Vertex::LAYOUT],
                compilation_options: Default::default(),
            },
            fragment: None,
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: Some(wgpu::Face::Back), // Back-face culling ensures front edges cast tight contact shadows
                front_face: wgpu::FrontFace::Ccw,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Less,
                stencil: Default::default(),
                bias: wgpu::DepthBiasState {
                    constant: 2,
                    slope_scale: 2.0,
                    clamp: 0.0,
                },
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        })
    }

    fn create_gbuffer_pipeline(
        device: &wgpu::Device,
        camera_bgl: &wgpu::BindGroupLayout,
        object_bgl: &wgpu::BindGroupLayout,
        wgsl: &str,
    ) -> wgpu::RenderPipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("approx_gbuffer_shader"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("approx_gbuffer_layout"),
            bind_group_layouts: &[camera_bgl, object_bgl],
            push_constant_ranges: &[],
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("approx_gbuffer_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[Vertex::LAYOUT],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[
                    Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8UnormSrgb,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                    Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba16Float,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                ],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: Some(wgpu::Face::Back),
                front_face: wgpu::FrontFace::Ccw,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Less,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        })
    }

    fn create_compact_pipeline(
        device: &wgpu::Device,
        compact_bgl: &wgpu::BindGroupLayout,
        wgsl: &str,
    ) -> wgpu::ComputePipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("approx_splat_compact_shader"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("approx_splat_compact_layout"),
            bind_group_layouts: &[compact_bgl],
            push_constant_ranges: &[],
        });
        device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("approx_splat_compact_pipeline"),
            layout: Some(&layout),
            module: &shader,
            entry_point: Some("cs_main"),
            compilation_options: Default::default(),
            cache: None,
        })
    }

    fn create_sky_bg_pipeline(
        device: &wgpu::Device,
        sky_bgl: &wgpu::BindGroupLayout,
        surface_format: wgpu::TextureFormat,
        wgsl: &str,
    ) -> wgpu::RenderPipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("approx_sky_bg_shader"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("approx_sky_bg_layout"),
            bind_group_layouts: &[sky_bgl],
            push_constant_ranges: &[],
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("approx_sky_bg_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        })
    }

    fn create_splat_draw_pipeline(
        device: &wgpu::Device,
        camera_bgl: &wgpu::BindGroupLayout,
        splat_read_bgl: &wgpu::BindGroupLayout,
        surface_format: wgpu::TextureFormat,
        wgsl: &str,
    ) -> wgpu::RenderPipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("approx_splat_draw_shader"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("approx_splat_draw_layout"),
            bind_group_layouts: &[camera_bgl, splat_read_bgl],
            push_constant_ranges: &[],
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("approx_splat_draw_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Less,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        })
    }

    fn create_stylize_pipeline(
        device: &wgpu::Device,
        stylize_bgl: &wgpu::BindGroupLayout,
        surface_format: wgpu::TextureFormat,
        wgsl: &str,
    ) -> wgpu::RenderPipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("approx_stylize_shader"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("approx_stylize_layout"),
            bind_group_layouts: &[stylize_bgl],
            push_constant_ranges: &[],
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("approx_stylize_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        })
    }

    fn create_post_bloom_pipeline(
        device: &wgpu::Device,
        post_bgl: &wgpu::BindGroupLayout,
        surface_format: wgpu::TextureFormat,
        wgsl: &str,
    ) -> wgpu::RenderPipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("approx_post_bloom_shader"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("approx_post_bloom_layout"),
            bind_group_layouts: &[post_bgl],
            push_constant_ranges: &[],
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("approx_post_bloom_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        })
    }

    fn create_debug_line_pipeline(
        device: &wgpu::Device,
        camera_bgl: &wgpu::BindGroupLayout,
        surface_format: wgpu::TextureFormat,
        wgsl: &str,
    ) -> wgpu::RenderPipeline {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("approx_debug_lines_shader"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("approx_debug_lines_layout"),
            bind_group_layouts: &[camera_bgl],
            push_constant_ranges: &[],
        });
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("approx_debug_lines_pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[LineVertex::LAYOUT],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::LineList,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn create_screen_gbuffer(
        device: &wgpu::Device,
        stylize_bgl: &wgpu::BindGroupLayout,
        post_bgl: &wgpu::BindGroupLayout,
        stylize_buffer: &wgpu::Buffer,
        post_buffer: &wgpu::Buffer,
        linear_sampler: &wgpu::Sampler,
        shadow_view: &wgpu::TextureView,
        width: u32,
        height: u32,
    ) -> ScreenGBuffer {
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let albedo_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("approx_screen_albedo"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let albedo_view = albedo_tex.create_view(&Default::default());

        let normal_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("approx_screen_normal"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let normal_view = normal_tex.create_view(&Default::default());

        let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("approx_screen_depth"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let depth_view = depth_tex.create_view(&Default::default());

        let hdr_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("approx_screen_hdr"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: HDR_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let hdr_view = hdr_tex.create_view(&Default::default());

        let stylize_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("approx_stylize_bg"),
            layout: stylize_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: stylize_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&albedo_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&normal_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&depth_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(shadow_view),
                },
            ],
        });

        let post_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("approx_post_bg"),
            layout: post_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: post_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&hdr_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(linear_sampler),
                },
            ],
        });

        ScreenGBuffer {
            width,
            height,
            _albedo_tex: albedo_tex,
            albedo_view,
            _normal_tex: normal_tex,
            normal_view,
            _depth_tex: depth_tex,
            depth_view,
            _hdr_tex: hdr_tex,
            hdr_view,
            stylize_bg,
            post_bg,
        }
    }

    fn create_cubemap_targets(
        device: &wgpu::Device,
        compact_bgl: &wgpu::BindGroupLayout,
        splat_read_bgl: &wgpu::BindGroupLayout,
        compact_params_buffer: &wgpu::Buffer,
        indirect_buffer: &wgpu::Buffer,
        shadow_view: &wgpu::TextureView,
        resolution: u32,
    ) -> CubemapTargets {
        let size = wgpu::Extent3d {
            width: resolution,
            height: resolution,
            depth_or_array_layers: 6,
        };
        let albedo_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("approx_cube_albedo"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let normal_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("approx_cube_normal"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("approx_cube_depth"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });

        let face_view = |tex: &wgpu::Texture, face: u32| {
            tex.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: face,
                array_layer_count: Some(1),
                ..Default::default()
            })
        };

        let albedo_face_views = std::array::from_fn(|i| face_view(&albedo_tex, i as u32));
        let normal_face_views = std::array::from_fn(|i| face_view(&normal_tex, i as u32));
        let depth_face_views = std::array::from_fn(|i| face_view(&depth_tex, i as u32));

        let array_desc = wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            base_array_layer: 0,
            array_layer_count: Some(6),
            ..Default::default()
        };
        let albedo_array_view = albedo_tex.create_view(&array_desc);
        let normal_array_view = normal_tex.create_view(&array_desc);
        let depth_array_view = depth_tex.create_view(&array_desc);

        let max_splats = (resolution * resolution * 4).min(1_048_576);
        let splat_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("approx_splat_storage_buf"),
            size: (max_splats as u64) * 80,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        let compact_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("approx_compact_bg"),
            layout: compact_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: compact_params_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&albedo_array_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&normal_array_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&depth_array_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: splat_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: indirect_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(shadow_view),
                },
            ],
        });

        let splat_draw_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("approx_splat_draw_bg"),
            layout: splat_read_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: splat_buffer.as_entire_binding(),
            }],
        });

        CubemapTargets {
            resolution,
            max_splats,
            _albedo_tex: albedo_tex,
            albedo_face_views,
            _normal_tex: normal_tex,
            normal_face_views,
            _depth_tex: depth_tex,
            depth_face_views,
            _splat_buffer: splat_buffer,
            compact_bg,
            splat_draw_bg,
        }
    }
}

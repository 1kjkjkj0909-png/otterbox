//! Embedded WGSL shaders + optional filesystem hot-reload watcher.
//!
//! Full lighting + Texel Splatting pipeline:
//! 0. `SHADOW_WGSL`: 2048x2048 orthographic directional sun shadow map.
//! 1. `GBUFFER_WGSL`: Rasterizes geometry into Albedo+Roughness, Normal+ObjectID, Depth.
//! 2. `SPLAT_COMPACT_WGSL`: Evaluates directional sun, shadow map, 3-zone sky irradiance, up to 16
//!    dynamic point lights, atmospheric fog, outlines, Bayer dithering, and palette quantization.
//! 3. `SPLAT_DRAW_WGSL`: Indirect world-space quad rasterizer with hardware depth test.
//! 4. `SKY_BG_WGSL`: Procedural atmospheric sky dome (zenith/horizon scattering, sun halo & disc,
//!    ground hemisphere & optional infinite world grid).
//! 5. `STYLIZE_WGSL`: Full lighting + shadows + sky irradiance for `StandardForward` mode.

#[cfg(feature = "hot-reload")]
use std::path::PathBuf;
#[cfg(feature = "hot-reload")]
use std::sync::mpsc::{self, Receiver};

/// Pass 0 — Directional Sun Shadow Map depth-only shader.
pub const SHADOW_WGSL: &str = r#"
struct ShadowCamera {
    view_proj: mat4x4<f32>,
};

struct ObjectUniform {
    model: mat4x4<f32>,
    normal_mat: mat4x4<f32>,
    base_color: vec4<f32>,
    material_params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> shadow_cam: ShadowCamera;
@group(1) @binding(0) var<uniform> obj: ObjectUniform;

struct VsIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
};

@vertex
fn vs_main(in: VsIn) -> @builtin(position) vec4<f32> {
    let world_pos = obj.model * vec4<f32>(in.position, 1.0);
    return shadow_cam.view_proj * world_pos;
}
"#;

/// Pass 1 / Forward G-Buffer shader.
pub const GBUFFER_WGSL: &str = r#"
struct CameraUniform {
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
};

struct ObjectUniform {
    model: mat4x4<f32>,
    normal_mat: mat4x4<f32>,
    base_color: vec4<f32>,
    material_params: vec4<f32>, // x = roughness, y = metallic, z = object_id
};

@group(0) @binding(0) var<uniform> cam: CameraUniform;
@group(1) @binding(0) var<uniform> obj: ObjectUniform;

struct VsIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_normal: vec3<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    let world_pos = obj.model * vec4<f32>(in.position, 1.0);
    out.clip_pos = cam.view_proj * world_pos;
    out.world_normal = normalize((obj.normal_mat * vec4<f32>(in.normal, 0.0)).xyz);
    out.color = in.color * obj.base_color;
    return out;
}

struct FsOut {
    @location(0) albedo: vec4<f32>,
    @location(1) normal_id: vec4<f32>,
};

@fragment
fn fs_main(in: VsOut) -> FsOut {
    var out: FsOut;
    let n = normalize(in.world_normal);
    out.albedo = vec4<f32>(in.color.rgb, obj.material_params.x);
    out.normal_id = vec4<f32>(n, obj.material_params.z);
    return out;
}
"#;

/// Pass 2A — Cubemap-Space Lighting (Sun + Shadow Map + Sky Irradiance + Point Lights),
/// Outlines, Frustum Culling & Clean Planar World-Space Splat Generation.
pub const SPLAT_COMPACT_WGSL: &str = r#"
struct PointLight {
    pos_range: vec4<f32>,       // xyz = world_pos, w = range
    color_intensity: vec4<f32>, // rgb = color, w = intensity
};

struct CompactParams {
    // grid_info.w flags: bit0=surface_align, bit1=shadows, bit2=sky_enabled, bit3=oklab_posterize
    capture_origin: vec4<f32>,  // xyz = snapped probe origin, w = splat_scale
    grid_info: vec4<u32>,       // x = cubemap_res, y = max_splats, z = face_mask, w = flags
    camera_planes: vec4<f32>,   // x = near, y = far, z = palette_count, w = lighting_mode
    light_dir: vec4<f32>,       // xyz = dir toward sun, w = sun_intensity
    light_color: vec4<f32>,     // rgb = sun color, w = shading_bands
    sky_zenith: vec4<f32>,      // rgb = zenith color, w = sky_light_intensity
    sky_horizon: vec4<f32>,     // rgb = horizon color, w = fog_density
    sky_ground: vec4<f32>,      // rgb = ground bounce, w = point_light_count
    outline_color: vec4<f32>,   // rgb = outline color, w = outline_enabled (0/1)
    outline_params: vec4<f32>,  // x = rel_depth_thresh, y = normal_thresh, z = dither_strength, w = shadow_res
    real_view_proj: mat4x4<f32>,
    shadow_view_proj: mat4x4<f32>,
    inv_view_proj: array<mat4x4<f32>, 6>,
    palette: array<vec4<f32>, 16>,
    point_lights: array<PointLight, 16>,
};

struct Splat {
    c0: vec4<f32>,
    c1: vec4<f32>,
    c2: vec4<f32>,
    c3: vec4<f32>,
    color: vec4<f32>,
};

struct DrawIndirectArgs {
    vertex_count: u32,
    instance_count: atomic<u32>,
    first_vertex: u32,
    first_instance: u32,
};

@group(0) @binding(0) var<uniform> p: CompactParams;
@group(0) @binding(1) var cube_albedo: texture_2d_array<f32>;
@group(0) @binding(2) var cube_normal: texture_2d_array<f32>;
@group(0) @binding(3) var cube_depth: texture_depth_2d_array;
@group(0) @binding(4) var<storage, read_write> splats: array<Splat>;
@group(0) @binding(5) var<storage, read_write> indirect: DrawIndirectArgs;
@group(0) @binding(6) var shadow_map: texture_depth_2d;

fn linearize_depth(d: f32, near: f32, far: f32) -> f32 {
    return (near * far) / max(far - d * (far - near), 0.0001);
}

fn unproject_cube(face: u32, u: f32, v: f32, depth: f32) -> vec3<f32> {
    let ndc = vec4<f32>(u * 2.0 - 1.0, (1.0 - v) * 2.0 - 1.0, depth, 1.0);
    let w = p.inv_view_proj[face] * ndc;
    return w.xyz / w.w;
}

fn sample_shadow(world_pos: vec3<f32>, normal: vec3<f32>, sun_dir: vec3<f32>) -> f32 {
    if ((p.grid_info.w & 2u) == 0u) {
        return 1.0;
    }
    let ndl = max(dot(normal, sun_dir), 0.0);
    let slope = clamp(1.0 - ndl, 0.0, 1.0);
    let biased = world_pos + normal * (0.015 + 0.03 * slope) + sun_dir * 0.01;
    let sc = p.shadow_view_proj * vec4<f32>(biased, 1.0);
    let ndc = sc.xyz / sc.w;
    if (abs(ndc.x) > 0.99 || abs(ndc.y) > 0.99 || ndc.z <= 0.0 || ndc.z >= 1.0) {
        return 1.0;
    }
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    let sres = i32(p.outline_params.w);
    let base_c = vec2<i32>(i32(uv.x * f32(sres)), i32(uv.y * f32(sres)));
    let z_bias = 0.00055 + 0.0010 * slope;

    // 3x3 PCF soft shadow filter (evaluated per cubemap texel -> silky soft & zero shimmer!)
    var lit = 0.0;
    for (var dy = -1; dy <= 1; dy = dy + 1) {
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            let coord = clamp(base_c + vec2<i32>(dx, dy), vec2<i32>(0), vec2<i32>(sres - 1));
            let map_depth = textureLoad(shadow_map, coord, 0);
            lit = lit + select(0.0, 1.0, ndc.z <= map_depth + z_bias);
        }
    }
    return lit / 9.0;
}

fn cbrt_pos(x: f32) -> f32 {
    return pow(max(x, 0.0), 1.0 / 3.0);
}

fn linear_to_oklab(c: vec3<f32>) -> vec3<f32> {
    let l = 0.4122214708 * c.r + 0.5363325363 * c.g + 0.0514459929 * c.b;
    let m = 0.2119034982 * c.r + 0.6806995451 * c.g + 0.1073969566 * c.b;
    let s = 0.0883024619 * c.r + 0.2817188376 * c.g + 0.6299787005 * c.b;
    let l_ = cbrt_pos(l);
    let m_ = cbrt_pos(m);
    let s_ = cbrt_pos(s);
    return vec3<f32>(
        0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_,
        1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_,
        0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_,
    );
}

fn oklab_to_linear(lab: vec3<f32>) -> vec3<f32> {
    let l_ = lab.x + 0.3963377774 * lab.y + 0.2158037573 * lab.z;
    let m_ = lab.x - 0.1055613458 * lab.y - 0.0638541728 * lab.z;
    let s_ = lab.x - 0.0894841775 * lab.y - 1.2914855480 * lab.z;
    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;
    return max(vec3<f32>(
         4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    ), vec3<f32>(0.0));
}

fn evaluate_sky_irradiance(normal: vec3<f32>) -> vec3<f32> {
    let sky_int = p.sky_zenith.w;
    if ((p.grid_info.w & 4u) == 0u) {
        return vec3<f32>(0.22, 0.24, 0.28);
    }
    let up = normal.y;
    let sky_top = mix(p.sky_horizon.rgb, p.sky_zenith.rgb, clamp(up, 0.0, 1.0));
    let sky_bot = mix(p.sky_horizon.rgb * 0.65, p.sky_ground.rgb, clamp(-up, 0.0, 1.0));
    let hemi = select(sky_bot, sky_top, up >= 0.0);
    return hemi * sky_int;
}

fn bayer4(px: vec2<i32>) -> f32 {
    let m = array<f32, 16>(
         0.0,  8.0,  2.0, 10.0,
        12.0,  4.0, 14.0,  6.0,
         3.0, 11.0,  1.0,  9.0,
        15.0,  7.0, 13.0,  5.0,
    );
    let x = px.x & 3;
    let y = px.y & 3;
    return (m[y * 4 + x] / 16.0) - 0.5;
}

fn quantize_palette(col: vec3<f32>, count: u32) -> vec3<f32> {
    var best = col;
    var best_dist = 1e9;
    for (var i: u32 = 0u; i < count; i = i + 1u) {
        let pc = p.palette[i].rgb;
        let d = dot(col - pc, col - pc);
        if (d < best_dist) {
            best_dist = d;
            best = pc;
        }
    }
    return best;
}

@compute @workgroup_size(8, 8, 1)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let res = p.grid_info.x;
    let face = gid.z;
    if (gid.x >= res || gid.y >= res || face >= 6u) {
        return;
    }
    if ((p.grid_info.z & (1u << face)) == 0u) {
        return;
    }

    let coord = vec2<i32>(i32(gid.x), i32(gid.y));
    let depth = textureLoad(cube_depth, coord, i32(face), 0);
    if (depth >= 0.99995) {
        return;
    }

    let inv_res = 1.0 / f32(res);
    let u_center = (f32(gid.x) + 0.5) * inv_res;
    let v_center = (f32(gid.y) + 0.5) * inv_res;
    let world_pos = unproject_cube(face, u_center, v_center, depth);

    // Compute-side frustum culling against the real camera
    let real_clip = p.real_view_proj * vec4<f32>(world_pos, 1.0);
    if (real_clip.w <= 0.02) {
        return;
    }
    let real_ndc = real_clip.xyz / real_clip.w;
    if (abs(real_ndc.x) > 1.20 || abs(real_ndc.y) > 1.20 || real_ndc.z < -0.05 || real_ndc.z > 1.02) {
        return;
    }

    let albedo_rough = textureLoad(cube_albedo, coord, i32(face), 0);
    let normal_id = textureLoad(cube_normal, coord, i32(face), 0);
    let albedo = albedo_rough.rgb;
    let roughness = clamp(albedo_rough.a, 0.08, 1.0);
    let normal = normalize(normal_id.xyz);
    let obj_id = normal_id.w;

    // 1) Lighting System: Sky Irradiance + Directional Sun + Crisp Texel Shadow + Point Lights
    let sun_dir = normalize(p.light_dir.xyz);
    let sun_ndl = max(dot(normal, sun_dir), 0.0);
    let shadow = select(0.0, sample_shadow(world_pos, normal, sun_dir), sun_ndl > 0.01);
    let sky_amb = evaluate_sky_irradiance(normal);

    let mode = u32(p.camera_planes.w + 0.5);
    let bands = max(p.light_color.w, 1.0);
    let dither = select(0.0, bayer4(coord) * p.outline_params.z, p.outline_params.z > 0.0005);

    let sun_lit = sun_ndl * shadow;
    var direct_light = vec3<f32>(0.0);
    var spec_light = vec3<f32>(0.0);

    if (mode == 0u) {
        direct_light = p.light_color.rgb * (sun_lit * p.light_dir.w * 0.85);
    } else if (mode == 1u) {
        // Soft smooth irradiance before OKLab posterization (prevents harsh linear RGB clipping)
        let diff = clamp(sun_lit, 0.0, 1.0);
        direct_light = p.light_color.rgb * (diff * p.light_dir.w);
    } else {
        let v_dir = normalize(p.capture_origin.xyz - world_pos);
        let h_dir = normalize(sun_dir + v_dir);
        let ndh = max(dot(normal, h_dir), 0.0);
        let shininess = mix(64.0, 10.0, roughness);
        let spec_raw = pow(ndh, shininess) * shadow * 0.35;
        direct_light = p.light_color.rgb * (sun_lit * p.light_dir.w);
        spec_light = p.light_color.rgb * (spec_raw * p.light_dir.w);
    }

    // Dynamic Point Lights (up to 16 from ECS `Light`)
    let pl_count = u32(p.sky_ground.w + 0.5);
    for (var li: u32 = 0u; li < pl_count; li = li + 1u) {
        let pl = p.point_lights[li];
        let to_l = pl.pos_range.xyz - world_pos;
        let d2 = dot(to_l, to_l);
        let range = max(pl.pos_range.w, 0.1);
        if (d2 < range * range) {
            let d = sqrt(max(d2, 0.0001));
            let l_dir = to_l / d;
            let ndl = max(dot(normal, l_dir), 0.0);
            let ratio = clamp(1.0 - d / range, 0.0, 1.0);
            let atten = (ratio * ratio) / (1.0 + 0.08 * d2);
            direct_light = direct_light + pl.color_intensity.rgb * (ndl * atten * pl.color_intensity.w);
        }
    }

    // 2) Cubemap-Space Contact AO + Convex Edge Highlights + Tinted Soft Outlines
    let origin = p.capture_origin.xyz;
    let view_dir = normalize(origin - world_pos);
    let grazing = max(abs(dot(view_dir, normal)), 0.14);
    let depth_thresh = p.outline_params.x / grazing;
    let near = p.camera_planes.x;
    let far = p.camera_planes.y;
    let lin_d = linearize_depth(depth, near, far);
    let max_c = i32(res) - 1;
    let offsets = array<vec2<i32>, 4>(
        vec2<i32>(-1, 0),
        vec2<i32>( 1, 0),
        vec2<i32>( 0,-1),
        vec2<i32>( 0, 1),
    );

    var is_dark_edge = false;
    var ao_occl = 0.0;

    for (var k = 0; k < 4; k = k + 1) {
        let nc = clamp(coord + offsets[k], vec2<i32>(0), vec2<i32>(max_c));
        let nd = textureLoad(cube_depth, nc, i32(face), 0);
        let n_norm_id = textureLoad(cube_normal, nc, i32(face), 0);
        let n_lin_d = linearize_depth(nd, near, far);
        let diff_obj = abs(n_norm_id.w - obj_id) > 0.5;
        let n_len = length(n_norm_id.xyz);
        let nn = select(normal, n_norm_id.xyz / max(n_len, 0.0001), n_len > 0.001);
        let same_plane = !diff_obj && n_len > 0.001 && dot(normal, nn) > 0.94;

        // Contact AO: ONLY when a different object or concave wall sits in front of our surface
        // (never triggers on flat floors/ramps/walls!).
        let depth_closer = lin_d - n_lin_d;
        if (!same_plane && nd < 0.99995 && depth_closer > 0.03 && depth_closer < 0.75) {
            let nu = (f32(nc.x) + 0.5) * inv_res;
            let nv = (f32(nc.y) + 0.5) * inv_res;
            let n_wp = unproject_cube(face, nu, nv, nd);
            if (dot(n_wp - world_pos, normal) > 0.02) {
                ao_occl = ao_occl + (1.0 - depth_closer / 0.75) * 0.14;
            }
        }

        if (p.outline_color.w > 0.5) {
            let rel_jump = (n_lin_d - lin_d) / max(lin_d, 0.6);
            if (nd >= 0.99995) {
                is_dark_edge = true;
            } else if (!same_plane && rel_jump > depth_thresh) {
                is_dark_edge = true;
            } else if (diff_obj && lin_d + 0.05 < n_lin_d) {
                is_dark_edge = true;
            } else if (n_len > 0.001 && 1.0 - dot(normal, nn) > p.outline_params.y) {
                // Only darken clearly concave creases; never brighten convex edges (eliminates
                // white flashing on thin grazing cube sides while moving!).
                let nu = (f32(nc.x) + 0.5) * inv_res;
                let nv = (f32(nc.y) + 0.5) * inv_res;
                let n_wp = unproject_cube(face, nu, nv, nd);
                let convexity = dot(n_wp - world_pos, normal);
                if (convexity > 0.035) {
                    is_dark_edge = true;
                }
            }
        }
    }

    let ao = clamp(1.0 - ao_occl, 0.55, 1.0);
    var color = albedo * (sky_amb * ao + direct_light) + spec_light;

    // 3) Perceptually Uniform OKLab Posterization + Pixel-Art Hue Shift (Dylan Ebert style!)
    if ((p.grid_info.w & 8u) != 0u && mode >= 1u) {
        // Gentle pre-compression so bright albedo surfaces keep rich chroma instead of clipping white
        let compressed = color / (vec3<f32>(1.0) + color * 0.28);
        var lab = linear_to_oklab(compressed);
        let t_band = (lab.x + dither) * bands;
        let band_idx = floor(t_band);
        // Smooth transition across band boundaries prevents entire flat cube faces from flashing
        // dark<->white when shadow PCF or physics micro-motion crosses a quantization threshold.
        let soft_frac = smoothstep(0.28, 0.72, t_band - band_idx);
        let q_l = clamp((band_idx + soft_frac) / bands, 0.0, 0.94);
        // Subtle cool-shadow / warm-highlight chroma tint in OKLab space
        let shadow_t = clamp(1.0 - q_l * 1.4, 0.0, 1.0);
        lab.x = q_l;
        lab.z = lab.z - shadow_t * 0.018 + q_l * 0.008;
        color = oklab_to_linear(lab);
    }

    // Apply soft tinted dark outline (no white convex bevel flashes!)
    if (is_dark_edge) {
        let tinted_dark = color * 0.36 + p.outline_color.rgb * 0.25;
        color = mix(color, tinted_dark, 0.72);
    }

    // 4) Atmospheric Distance Fog (Aerial Perspective toward sky horizon)
    let dist = length(world_pos - origin);
    if ((p.grid_info.w & 4u) != 0u && p.sky_horizon.w > 0.001) {
        let fog_factor = clamp(1.0 - exp(-dist * p.sky_horizon.w * 0.022), 0.0, 0.85);
        color = mix(color, p.sky_horizon.rgb, fog_factor);
    }

    // 5) Optional retro palette quantization
    let pal_count = u32(p.camera_planes.z + 0.5);
    if (pal_count > 0u) {
        color = quantize_palette(max(color + vec3<f32>(dither), vec3<f32>(0.0)), pal_count);
    }

    // 6) Build strictly PLANAR, un-twisted world-space square quad in the cubemap face plane!
    // Tiny deterministic sub-ULP depth tie-breaker prevents Z-fighting flicker between adjacent
    // overlapping splats emitted in arbitrary GPU workgroup atomicAdd order.
    let tie = f32((gid.x & 1u) + ((gid.y & 1u) * 2u)) * 1.5e-6;
    let edge_prio = select(0.0, 4.0e-6, is_dark_edge);
    let stable_depth = max(depth - edge_prio - tie, 0.0001);

    let half_step = 0.5 * inv_res * p.capture_origin.w;
    let u0 = u_center - half_step;
    let u1 = u_center + half_step;
    let v0 = v_center - half_step;
    let v1 = v_center + half_step;

    var c0 = unproject_cube(face, u0, v1, stable_depth);
    var c1 = unproject_cube(face, u1, v1, stable_depth);
    var c2 = unproject_cube(face, u1, v0, stable_depth);
    var c3 = unproject_cube(face, u0, v0, stable_depth);

    // Optional gentle planar surface tilt ONLY on clearly front-facing surfaces (dot > 0.78),
    // never on grazing edges/walls -> keeps quads 100% planar and artifact-free!
    if ((p.grid_info.w & 1u) != 0u) {
        if (dot(view_dir, normal) > 0.78) {
            let axis_u = (c1 - c0) * 0.5;
            let axis_v = (c3 - c0) * 0.5;
            let u_proj = axis_u - normal * dot(axis_u, normal);
            let v_proj = axis_v - normal * dot(axis_v, normal);
            let u_fin = select(axis_u, normalize(u_proj) * length(axis_u), length(u_proj) > 0.0001);
            let v_fin = select(axis_v, normalize(v_proj) * length(axis_v), length(v_proj) > 0.0001);
            c0 = world_pos - u_fin - v_fin;
            c1 = world_pos + u_fin - v_fin;
            c2 = world_pos + u_fin + v_fin;
            c3 = world_pos - u_fin + v_fin;
        }
    }

    let idx = atomicAdd(&indirect.instance_count, 1u);
    if (idx >= p.grid_info.y) {
        return;
    }

    var s: Splat;
    s.c0 = vec4<f32>(c0, 1.0);
    s.c1 = vec4<f32>(c1, 1.0);
    s.c2 = vec4<f32>(c2, 1.0);
    s.c3 = vec4<f32>(c3, 1.0);
    s.color = vec4<f32>(color, 1.0);
    splats[idx] = s;
}
"#;

/// Pass 2B — Indirect World-Space Quad Rasterizer.
pub const SPLAT_DRAW_WGSL: &str = r#"
struct CameraUniform {
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
};

struct Splat {
    c0: vec4<f32>,
    c1: vec4<f32>,
    c2: vec4<f32>,
    c3: vec4<f32>,
    color: vec4<f32>,
};

@group(0) @binding(0) var<uniform> cam: CameraUniform;
@group(1) @binding(0) var<storage, read> splats: array<Splat>;

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) @interpolate(flat) color: vec4<f32>,
};

@vertex
fn vs_main(
    @builtin(vertex_index) vid: u32,
    @builtin(instance_index) iid: u32,
) -> VsOut {
    let s = splats[iid];
    var wp: vec3<f32>;
    switch (vid) {
        case 0u: { wp = s.c0.xyz; }
        case 1u: { wp = s.c1.xyz; }
        case 2u: { wp = s.c2.xyz; }
        case 3u: { wp = s.c0.xyz; }
        case 4u: { wp = s.c2.xyz; }
        default: { wp = s.c3.xyz; }
    }

    var out: VsOut;
    out.clip_pos = cam.view_proj * vec4<f32>(wp, 1.0);
    out.color = s.color;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return in.color;
}
"#;

/// Procedural Atmospheric Sky Dome + Sun Halo/Disc + Optional Infinite World Grid.
pub const SKY_BG_WGSL: &str = r#"
struct PointLight {
    pos_range: vec4<f32>,
    color_intensity: vec4<f32>,
};

struct StylizeUniform {
    inv_view_proj: mat4x4<f32>,
    shadow_view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    clear_color: vec4<f32>,       // rgb = solid fallback color, w = show_grid (0/1)
    light_dir: vec4<f32>,         // xyz = dir toward sun, w = sun_intensity
    light_color: vec4<f32>,       // rgb = sun color, w = lighting_mode
    sky_zenith: vec4<f32>,        // rgb = zenith, w = sky_light_intensity
    sky_horizon: vec4<f32>,       // rgb = horizon, w = fog_density
    sky_ground: vec4<f32>,        // rgb = ground, w = point_light_count
    outline_color: vec4<f32>,     // rgb = outline color, w = outline_enabled (0/1)
    params: vec4<f32>,            // x = bands, y = rel_depth_thresh, z = normal_thresh, w = dither
    screen_info: vec4<f32>,       // x = width, y = height, z = palette_count, w = near
    extra: vec4<f32>,             // x = far, y = sky_enabled (0/1), z = shadows_enabled (0/1), w = shadow_res
    palette: array<vec4<f32>, 16>,
    point_lights: array<PointLight, 16>,
};

@group(0) @binding(0) var<uniform> u: StylizeUniform;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>( 3.0,  1.0),
        vec2<f32>(-1.0,  1.0),
    );
    let p = positions[vid];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

fn reconstruct_world(uv: vec2<f32>, depth: f32) -> vec3<f32> {
    let ndc = vec4<f32>(uv.x * 2.0 - 1.0, (1.0 - uv.y) * 2.0 - 1.0, depth, 1.0);
    let w = u.inv_view_proj * ndc;
    return w.xyz / w.w;
}

fn eval_sky(ray_dir: vec3<f32>) -> vec3<f32> {
    if (u.extra.y < 0.5) {
        return u.clear_color.rgb;
    }
    let up = ray_dir.y;
    var col: vec3<f32>;
    if (up >= 0.0) {
        let t = pow(clamp(up, 0.0, 1.0), 0.52);
        col = mix(u.sky_horizon.rgb, u.sky_zenith.rgb, t);
    } else {
        let t = pow(clamp(-up, 0.0, 1.0), 0.45);
        col = mix(u.sky_horizon.rgb * 0.72, u.sky_ground.rgb, t);
    }

    // Atmospheric Mie glow + crisp sun disc
    let sun_dir = normalize(u.light_dir.xyz);
    let sun_dot = max(dot(ray_dir, sun_dir), 0.0);
    let halo = pow(sun_dot, 16.0) * 0.35 + pow(sun_dot, 128.0) * 0.55;
    let disc = smoothstep(0.9985, 0.9994, sun_dot) * 1.8;
    col = col + u.light_color.rgb * (halo + disc) * clamp(u.light_dir.w, 0.2, 1.5);
    return col / (vec3<f32>(1.0) + col * 0.2);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let far_world = reconstruct_world(in.uv, 0.999);
    let ray_dir = normalize(far_world - u.camera_pos.xyz);
    var color = eval_sky(ray_dir);

    if (u.clear_color.w > 0.5 && ray_dir.y < -0.002) {
        let t = -u.camera_pos.y / ray_dir.y;
        if (t > 0.0 && t < 180.0) {
            let hit = u.camera_pos.xyz + ray_dir * t;
            let g = abs(fract(hit.xz - 0.5) - 0.5) / max(fwidth(hit.xz), vec2<f32>(0.01));
            let line = 1.0 - min(min(g.x, g.y), 1.0);
            let fade = exp(-t * 0.025);
            let grid_col = mix(u.sky_horizon.rgb, vec3<f32>(0.45, 0.50, 0.58), 0.5);
            color = mix(color, grid_col, line * fade * 0.38);
        }
    }

    return vec4<f32>(color, 1.0);
}
"#;

/// Pass 3 (StandardForward mode) — Sky Dome + Sky Irradiance + Shadows + Point Lights + Outlines.
pub const STYLIZE_WGSL: &str = r#"
struct PointLight {
    pos_range: vec4<f32>,
    color_intensity: vec4<f32>,
};

struct StylizeUniform {
    inv_view_proj: mat4x4<f32>,
    shadow_view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    clear_color: vec4<f32>,
    light_dir: vec4<f32>,
    light_color: vec4<f32>,
    sky_zenith: vec4<f32>,
    sky_horizon: vec4<f32>,
    sky_ground: vec4<f32>,
    outline_color: vec4<f32>,
    params: vec4<f32>,
    screen_info: vec4<f32>,
    extra: vec4<f32>,
    palette: array<vec4<f32>, 16>,
    point_lights: array<PointLight, 16>,
};

@group(0) @binding(0) var<uniform> u: StylizeUniform;
@group(0) @binding(1) var g_albedo: texture_2d<f32>;
@group(0) @binding(2) var g_normal: texture_2d<f32>;
@group(0) @binding(3) var g_depth: texture_depth_2d;
@group(0) @binding(4) var shadow_map: texture_depth_2d;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>( 3.0,  1.0),
        vec2<f32>(-1.0,  1.0),
    );
    let p = positions[vid];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

fn linearize_depth(d: f32, near: f32, far: f32) -> f32 {
    return (near * far) / max(far - d * (far - near), 0.0001);
}

fn reconstruct_world(uv: vec2<f32>, depth: f32) -> vec3<f32> {
    let ndc = vec4<f32>(uv.x * 2.0 - 1.0, (1.0 - uv.y) * 2.0 - 1.0, depth, 1.0);
    let w = u.inv_view_proj * ndc;
    return w.xyz / w.w;
}

fn sample_shadow(world_pos: vec3<f32>, normal: vec3<f32>, sun_dir: vec3<f32>) -> f32 {
    if (u.extra.z < 0.5) {
        return 1.0;
    }
    let ndl = max(dot(normal, sun_dir), 0.0);
    let slope = clamp(1.0 - ndl, 0.0, 1.0);
    let biased = world_pos + normal * (0.018 + 0.035 * slope) + sun_dir * 0.012;
    let sc = u.shadow_view_proj * vec4<f32>(biased, 1.0);
    let ndc = sc.xyz / sc.w;
    if (abs(ndc.x) > 0.99 || abs(ndc.y) > 0.99 || ndc.z <= 0.0 || ndc.z >= 1.0) {
        return 1.0;
    }
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    let sres = i32(u.extra.w);
    let base_c = vec2<i32>(i32(uv.x * f32(sres)), i32(uv.y * f32(sres)));
    let z_bias = 0.0005 + 0.0010 * slope;

    var lit = 0.0;
    for (var dy = -1; dy <= 1; dy = dy + 1) {
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            let coord = clamp(base_c + vec2<i32>(dx, dy), vec2<i32>(0), vec2<i32>(sres - 1));
            let map_depth = textureLoad(shadow_map, coord, 0);
            lit = lit + select(0.0, 1.0, ndc.z <= map_depth + z_bias);
        }
    }
    return lit / 9.0;
}

fn eval_sky(ray_dir: vec3<f32>) -> vec3<f32> {
    if (u.extra.y < 0.5) {
        return u.clear_color.rgb;
    }
    let up = ray_dir.y;
    var col: vec3<f32>;
    if (up >= 0.0) {
        let t = pow(clamp(up, 0.0, 1.0), 0.52);
        col = mix(u.sky_horizon.rgb, u.sky_zenith.rgb, t);
    } else {
        let t = pow(clamp(-up, 0.0, 1.0), 0.45);
        col = mix(u.sky_horizon.rgb * 0.72, u.sky_ground.rgb, t);
    }
    let sun_dir = normalize(u.light_dir.xyz);
    let sun_dot = max(dot(ray_dir, sun_dir), 0.0);
    let halo = pow(sun_dot, 16.0) * 0.35 + pow(sun_dot, 128.0) * 0.55;
    let disc = smoothstep(0.9985, 0.9994, sun_dot) * 1.8;
    return col + u.light_color.rgb * (halo + disc) * clamp(u.light_dir.w, 0.2, 1.5);
}

fn bayer4(px: vec2<i32>) -> f32 {
    let m = array<f32, 16>(
         0.0,  8.0,  2.0, 10.0,
        12.0,  4.0, 14.0,  6.0,
         3.0, 11.0,  1.0,  9.0,
        15.0,  7.0, 13.0,  5.0,
    );
    let x = px.x & 3;
    let y = px.y & 3;
    return (m[y * 4 + x] / 16.0) - 0.5;
}

fn quantize_palette(col: vec3<f32>, count: u32) -> vec3<f32> {
    var best = col;
    var best_dist = 1e9;
    for (var i: u32 = 0u; i < count; i = i + 1u) {
        let p = u.palette[i].rgb;
        let d = dot(col - p, col - p);
        if (d < best_dist) {
            best_dist = d;
            best = p;
        }
    }
    return best;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let w_i = i32(u.screen_info.x);
    let h_i = i32(u.screen_info.y);
    let px = clamp(vec2<i32>(i32(in.pos.x), i32(in.pos.y)), vec2<i32>(0), vec2<i32>(w_i - 1, h_i - 1));

    let depth = textureLoad(g_depth, px, 0);
    let is_sky = depth >= 0.99995;

    var color: vec3<f32>;

    if (is_sky) {
        let far_world = reconstruct_world(in.uv, 0.999);
        let ray_dir = normalize(far_world - u.camera_pos.xyz);
        color = eval_sky(ray_dir);
        if (u.clear_color.w > 0.5 && ray_dir.y < -0.002) {
            let t = -u.camera_pos.y / ray_dir.y;
            if (t > 0.0 && t < 180.0) {
                let hit = u.camera_pos.xyz + ray_dir * t;
                let g = abs(fract(hit.xz - 0.5) - 0.5) / max(fwidth(hit.xz), vec2<f32>(0.01));
                let line = 1.0 - min(min(g.x, g.y), 1.0);
                let fade = exp(-t * 0.025);
                let grid_col = mix(u.sky_horizon.rgb, vec3<f32>(0.45, 0.50, 0.58), 0.5);
                color = mix(color, grid_col, line * fade * 0.38);
            }
        }
    } else {
        let albedo_rough = textureLoad(g_albedo, px, 0);
        let normal_id = textureLoad(g_normal, px, 0);
        let albedo = albedo_rough.rgb;
        let roughness = clamp(albedo_rough.a, 0.08, 1.0);
        let normal = normalize(normal_id.xyz);
        let obj_id = normal_id.w;
        let wp = reconstruct_world(in.uv, depth);

        let sun_dir = normalize(u.light_dir.xyz);
        let sun_ndl = max(dot(normal, sun_dir), 0.0);
        let shadow = select(0.0, sample_shadow(wp, normal, sun_dir), sun_ndl > 0.01);

        let sky_amb = select(
            vec3<f32>(0.22, 0.24, 0.28),
            select(
                mix(u.sky_horizon.rgb * 0.65, u.sky_ground.rgb, clamp(-normal.y, 0.0, 1.0)),
                mix(u.sky_horizon.rgb, u.sky_zenith.rgb, clamp(normal.y, 0.0, 1.0)),
                normal.y >= 0.0,
            ) * u.sky_zenith.w,
            u.extra.y > 0.5,
        );

        let mode = u32(u.light_color.w + 0.5);
        let bands = max(u.params.x, 1.0);
        let sun_lit = sun_ndl * shadow;
        var direct = vec3<f32>(0.0);
        var spec = vec3<f32>(0.0);

        if (mode == 0u) {
            direct = u.light_color.rgb * (sun_lit * u.light_dir.w * 0.85);
        } else if (mode == 1u) {
            // Smooth irradiance (avoid harsh linear step-popping on moving/rotating cubes)
            direct = u.light_color.rgb * (clamp(sun_lit, 0.0, 1.0) * u.light_dir.w);
        } else {
            let v_dir = normalize(u.camera_pos.xyz - wp);
            let h_dir = normalize(sun_dir + v_dir);
            let ndh = max(dot(normal, h_dir), 0.0);
            let shininess = mix(72.0, 8.0, roughness);
            let spec_raw = pow(ndh, shininess) * shadow * 0.45;
            let diff_q = floor(sun_lit * bands + 0.5) / bands;
            let spec_q = floor(spec_raw * bands + 0.5) / bands;
            direct = u.light_color.rgb * (diff_q * u.light_dir.w);
            spec = u.light_color.rgb * (spec_q * u.light_dir.w);
        }

        let pl_count = u32(u.sky_ground.w + 0.5);
        for (var li: u32 = 0u; li < pl_count; li = li + 1u) {
            let pl = u.point_lights[li];
            let to_l = pl.pos_range.xyz - wp;
            let d2 = dot(to_l, to_l);
            let range = max(pl.pos_range.w, 0.1);
            if (d2 < range * range) {
                let d = sqrt(max(d2, 0.0001));
                let l_dir = to_l / d;
                let ndl = max(dot(normal, l_dir), 0.0);
                let ratio = clamp(1.0 - d / range, 0.0, 1.0);
                let atten = (ratio * ratio) / (1.0 + 0.08 * d2);
                direct = direct + pl.color_intensity.rgb * (ndl * atten * pl.color_intensity.w);
            }
        }

        color = albedo * (sky_amb + direct) + spec;

        if (u.extra.y > 0.5 && u.sky_horizon.w > 0.001) {
            let dist = length(wp - u.camera_pos.xyz);
            let fog_factor = clamp(1.0 - exp(-dist * u.sky_horizon.w * 0.025), 0.0, 0.85);
            color = mix(color, u.sky_horizon.rgb, fog_factor);
        }

        if (u.outline_color.w > 0.5) {
            let near = u.screen_info.w;
            let far = u.extra.x;
            let lin_d = linearize_depth(depth, near, far);
            let view_dir = normalize(u.camera_pos.xyz - wp);
            let grazing = max(abs(dot(view_dir, normal)), 0.14);
            let depth_thresh = u.params.y / grazing;
            let offsets = array<vec2<i32>, 4>(
                vec2<i32>(-1, 0),
                vec2<i32>( 1, 0),
                vec2<i32>( 0,-1),
                vec2<i32>( 0, 1),
            );
            var is_edge = false;
            for (var k = 0; k < 4; k = k + 1) {
                let nc = clamp(px + offsets[k], vec2<i32>(0), vec2<i32>(w_i - 1, h_i - 1));
                let nd = textureLoad(g_depth, nc, 0);
                let n_norm_id = textureLoad(g_normal, nc, 0);
                let n_lin_d = linearize_depth(nd, near, far);
                let diff_obj = abs(n_norm_id.w - obj_id) > 0.5;
                let n_len = length(n_norm_id.xyz);
                let nn = select(normal, n_norm_id.xyz / max(n_len, 0.0001), n_len > 0.001);
                let same_plane = !diff_obj && n_len > 0.001 && dot(normal, nn) > 0.94;
                let rel_jump = (n_lin_d - lin_d) / max(lin_d, 0.6);
                if (nd >= 0.99995 || (!same_plane && rel_jump > depth_thresh)) {
                    is_edge = true;
                    break;
                }
                if (diff_obj && lin_d + 0.05 < n_lin_d) {
                    is_edge = true;
                    break;
                }
                if (n_len > 0.001 && 1.0 - dot(normal, nn) > u.params.z) {
                    is_edge = true;
                    break;
                }
            }
            if (is_edge) {
                color = mix(color, u.outline_color.rgb, 0.85);
            }
        }
    }

    color = color / (vec3<f32>(1.0) + color * 0.25);
    let dither = bayer4(px) * u.params.w;
    color = max(color + vec3<f32>(dither), vec3<f32>(0.0));

    let pal_count = u32(u.screen_info.z + 0.5);
    if (pal_count > 0u) {
        color = quantize_palette(color, pal_count);
    }

    return vec4<f32>(color, 1.0);
}
"#;

/// Pass 3B — Soft HDR Bloom + ACES Filmic Tonemap Composite (screen-space, Shallot look!).
pub const POST_BLOOM_WGSL: &str = r#"
struct PostUniform {
    params: vec4<f32>, // x = bloom_intensity, y = bloom_threshold, z = inv_width, w = inv_height
};

@group(0) @binding(0) var<uniform> post: PostUniform;
@group(0) @binding(1) var scene_hdr: texture_2d<f32>;
@group(0) @binding(2) var scene_sampler: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    let positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -3.0),
        vec2<f32>( 3.0,  1.0),
        vec2<f32>(-1.0,  1.0),
    );
    let p = positions[vid];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

fn bright_pass(c: vec3<f32>, thresh: f32) -> vec3<f32> {
    let lum = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
    let soft = max(lum - thresh, 0.0) / max(lum, 0.0001);
    return c * soft;
}

fn aces_filmic(x: vec3<f32>) -> vec3<f32> {
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    return clamp((x * (a * x + b)) / (x * (c * x + d) + e), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn sample_bloom(uv: vec2<f32>, offset: vec2<f32>, thresh: f32) -> vec3<f32> {
    let s1 = textureSampleLevel(scene_hdr, scene_sampler, uv + offset * 3.5, 0.0).rgb;
    let s2 = textureSampleLevel(scene_hdr, scene_sampler, uv + offset * 9.0, 0.0).rgb;
    return bright_pass(s1, thresh) * 0.65 + bright_pass(s2, thresh) * 0.35;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let base = textureSampleLevel(scene_hdr, scene_sampler, in.uv, 0.0).rgb;
    let bloom_int = post.params.x;
    let thresh = post.params.y;
    let t = vec2<f32>(post.params.z, post.params.w);

    var glow = vec3<f32>(0.0);
    if (bloom_int > 0.001) {
        let d = 0.70710678;
        glow = sample_bloom(in.uv, vec2<f32>( t.x,  0.0), thresh)
             + sample_bloom(in.uv, vec2<f32>(-t.x,  0.0), thresh)
             + sample_bloom(in.uv, vec2<f32>( 0.0,  t.y), thresh)
             + sample_bloom(in.uv, vec2<f32>( 0.0, -t.y), thresh)
             + sample_bloom(in.uv, vec2<f32>( t.x * d,  t.y * d), thresh)
             + sample_bloom(in.uv, vec2<f32>(-t.x * d,  t.y * d), thresh)
             + sample_bloom(in.uv, vec2<f32>( t.x * d, -t.y * d), thresh)
             + sample_bloom(in.uv, vec2<f32>(-t.x * d, -t.y * d), thresh);
        glow = glow * 0.125;
    }

    let color = base + glow * bloom_int;
    return vec4<f32>(aces_filmic(color), 1.0);
}
"#;

/// Pass 4 — Crisp wireframe debug lines (colliders, axes, raycasts).
pub const DEBUG_LINES_WGSL: &str = r#"
struct CameraUniform {
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
};

@group(0) @binding(0) var<uniform> cam: CameraUniform;

struct LineVsIn {
    @location(0) position: vec3<f32>,
    @location(1) color: vec4<f32>,
};

struct LineVsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_main(in: LineVsIn) -> LineVsOut {
    var out: LineVsOut;
    out.clip_pos = cam.view_proj * vec4<f32>(in.position, 1.0);
    out.color = in.color;
    return out;
}

@fragment
fn fs_main(in: LineVsOut) -> @location(0) vec4<f32> {
    return in.color;
}
"#;

/// Optional WGSL hot-reload watcher monitoring a directory of `.wgsl` overrides.
pub struct ShaderHotReloader {
    #[cfg(feature = "hot-reload")]
    _watcher: Option<notify::RecommendedWatcher>,
    #[cfg(feature = "hot-reload")]
    rx: Option<Receiver<PathBuf>>,
    #[cfg(feature = "hot-reload")]
    shader_dir: Option<PathBuf>,
}

impl Default for ShaderHotReloader {
    fn default() -> Self {
        Self::new()
    }
}

impl ShaderHotReloader {
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "hot-reload")]
            _watcher: None,
            #[cfg(feature = "hot-reload")]
            rx: None,
            #[cfg(feature = "hot-reload")]
            shader_dir: None,
        }
    }

    #[cfg(feature = "hot-reload")]
    pub fn watch_dir(&mut self, dir: impl Into<PathBuf>) -> Result<(), String> {
        use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
        let dir_path = dir.into();
        let (tx, rx) = mpsc::channel();
        let mut watcher = RecommendedWatcher::new(
            move |res: Result<notify::Event, notify::Error>| {
                if let Ok(ev) = res {
                    if matches!(ev.kind, EventKind::Modify(_) | EventKind::Create(_)) {
                        for p in ev.paths {
                            if p.extension().and_then(|s| s.to_str()) == Some("wgsl") {
                                let _ = tx.send(p);
                            }
                        }
                    }
                }
            },
            Config::default(),
        )
        .map_err(|e| e.to_string())?;

        watcher
            .watch(&dir_path, RecursiveMode::NonRecursive)
            .map_err(|e| e.to_string())?;
        self._watcher = Some(watcher);
        self.rx = Some(rx);
        self.shader_dir = Some(dir_path);
        Ok(())
    }

    pub fn poll_changed(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        #[cfg(feature = "hot-reload")]
        if let Some(rx) = &self.rx {
            while let Ok(path) = rx.try_recv() {
                if let (Some(name), Ok(src)) = (
                    path.file_name().and_then(|s| s.to_str()),
                    std::fs::read_to_string(&path),
                ) {
                    out.push((name.to_string(), src));
                }
            }
        }
        out
    }
}

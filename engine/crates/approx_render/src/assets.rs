use approx_core::{Handle, MaterialAsset, MeshAsset};
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use std::path::Path;
use wgpu::util::DeviceExt;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub color: [f32; 4],
}

impl Vertex {
    pub const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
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
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                offset: 24,
                shader_location: 2,
                format: wgpu::VertexFormat::Float32x2,
            },
            wgpu::VertexAttribute {
                offset: 32,
                shader_location: 3,
                format: wgpu::VertexFormat::Float32x4,
            },
        ],
    };
}

/// CPU-side mesh ready for upload to GPU.
#[derive(Debug, Clone)]
pub struct CpuMesh {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub bounds_radius: f32,
}

impl CpuMesh {
    pub fn from_parts(vertices: Vec<Vertex>, indices: Vec<u32>) -> Self {
        let mut max_r2 = 0.0f32;
        for v in &vertices {
            let p = Vec3::from_array(v.position);
            max_r2 = max_r2.max(p.length_squared());
        }
        Self {
            vertices,
            indices,
            bounds_radius: max_r2.sqrt().max(0.01),
        }
    }

    /// Generates a flat-shaded cuboid with half extents `(hx, hy, hz)`.
    pub fn cuboid(hx: f32, hy: f32, hz: f32) -> Self {
        let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
            // +Z
            ([0.0, 0.0, 1.0], [[-hx, -hy, hz], [hx, -hy, hz], [hx, hy, hz], [-hx, hy, hz]]),
            // -Z
            ([0.0, 0.0, -1.0], [[hx, -hy, -hz], [-hx, -hy, -hz], [-hx, hy, -hz], [hx, hy, -hz]]),
            // +X
            ([1.0, 0.0, 0.0], [[hx, -hy, hz], [hx, -hy, -hz], [hx, hy, -hz], [hx, hy, hz]]),
            // -X
            ([-1.0, 0.0, 0.0], [[-hx, -hy, -hz], [-hx, -hy, hz], [-hx, hy, hz], [-hx, hy, -hz]]),
            // +Y
            ([0.0, 1.0, 0.0], [[-hx, hy, hz], [hx, hy, hz], [hx, hy, -hz], [-hx, hy, -hz]]),
            // -Y
            ([0.0, -1.0, 0.0], [[-hx, -hy, -hz], [hx, -hy, -hz], [hx, -hy, hz], [-hx, -hy, hz]]),
        ];
        let uvs = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];

        let mut vertices = Vec::with_capacity(24);
        let mut indices = Vec::with_capacity(36);
        for (normal, corners) in faces {
            let base = vertices.len() as u32;
            for (i, pos) in corners.into_iter().enumerate() {
                vertices.push(Vertex {
                    position: pos,
                    normal,
                    uv: uvs[i],
                    color: [1.0, 1.0, 1.0, 1.0],
                });
            }
            indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        }
        Self::from_parts(vertices, indices)
    }

    /// Generates a UV sphere.
    pub fn sphere(radius: f32, rings: u32, sectors: u32) -> Self {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();

        for r in 0..=rings {
            let v = r as f32 / rings as f32;
            let phi = v * std::f32::consts::PI;
            for s in 0..=sectors {
                let u = s as f32 / sectors as f32;
                let theta = u * std::f32::consts::TAU;
                let nx = phi.sin() * theta.cos();
                let ny = phi.cos();
                let nz = phi.sin() * theta.sin();
                vertices.push(Vertex {
                    position: [nx * radius, ny * radius, nz * radius],
                    normal: [nx, ny, nz],
                    uv: [u, v],
                    color: [1.0, 1.0, 1.0, 1.0],
                });
            }
        }

        let stride = sectors + 1;
        for r in 0..rings {
            for s in 0..sectors {
                let i0 = r * stride + s;
                let i1 = i0 + 1;
                let i2 = i0 + stride;
                let i3 = i2 + 1;
                // Counter-clockwise (CCW) outward winding so front faces are rendered, not the inside back wall!
                indices.extend_from_slice(&[i0, i1, i2, i1, i3, i2]);
            }
        }
        Self::from_parts(vertices, indices)
    }

    /// Generates an upright Y-axis cylinder with `half_height` and `radius` (outward CCW winding).
    pub fn cylinder(half_height: f32, radius: f32, sectors: u32) -> Self {
        let sectors = sectors.max(6);
        let mut vertices = Vec::new();
        let mut indices = Vec::new();

        // Side wall (smooth radial normals)
        let side_base = vertices.len() as u32;
        for s in 0..=sectors {
            let u = s as f32 / sectors as f32;
            let theta = u * std::f32::consts::TAU;
            let nx = theta.cos();
            let nz = theta.sin();
            vertices.push(Vertex {
                position: [nx * radius, half_height, nz * radius],
                normal: [nx, 0.0, nz],
                uv: [u, 0.0],
                color: [1.0; 4],
            });
            vertices.push(Vertex {
                position: [nx * radius, -half_height, nz * radius],
                normal: [nx, 0.0, nz],
                uv: [u, 1.0],
                color: [1.0; 4],
            });
        }
        for s in 0..sectors {
            let t0 = side_base + s * 2;
            let b0 = t0 + 1;
            let t1 = t0 + 2;
            let b1 = t0 + 3;
            // Looking from outside (+nx, +nz), theta increases clockwise around +Y,
            // so CCW outward is (t0, t1, b0) and (t1, b1, b0).
            indices.extend_from_slice(&[t0, t1, b0, t1, b1, b0]);
        }

        // Top cap (+Y)
        let top_center = vertices.len() as u32;
        vertices.push(Vertex {
            position: [0.0, half_height, 0.0],
            normal: [0.0, 1.0, 0.0],
            uv: [0.5, 0.5],
            color: [1.0; 4],
        });
        for s in 0..=sectors {
            let theta = (s as f32 / sectors as f32) * std::f32::consts::TAU;
            let x = theta.cos();
            let z = theta.sin();
            vertices.push(Vertex {
                position: [x * radius, half_height, z * radius],
                normal: [0.0, 1.0, 0.0],
                uv: [0.5 + 0.5 * x, 0.5 + 0.5 * z],
                color: [1.0; 4],
            });
        }
        for s in 0..sectors {
            let v0 = top_center + 1 + s;
            let v1 = v0 + 1;
            // Outward normal +Y: (center, v1, v0)
            indices.extend_from_slice(&[top_center, v1, v0]);
        }

        // Bottom cap (-Y)
        let bot_center = vertices.len() as u32;
        vertices.push(Vertex {
            position: [0.0, -half_height, 0.0],
            normal: [0.0, -1.0, 0.0],
            uv: [0.5, 0.5],
            color: [1.0; 4],
        });
        for s in 0..=sectors {
            let theta = (s as f32 / sectors as f32) * std::f32::consts::TAU;
            let x = theta.cos();
            let z = theta.sin();
            vertices.push(Vertex {
                position: [x * radius, -half_height, z * radius],
                normal: [0.0, -1.0, 0.0],
                uv: [0.5 + 0.5 * x, 0.5 + 0.5 * z],
                color: [1.0; 4],
            });
        }
        for s in 0..sectors {
            let v0 = bot_center + 1 + s;
            let v1 = v0 + 1;
            // Outward normal -Y: (center, v0, v1)
            indices.extend_from_slice(&[bot_center, v0, v1]);
        }

        Self::from_parts(vertices, indices)
    }

    /// Generates an upright Y-axis capsule (`half_height` = half-length of cylindrical middle, `radius` = cap radius).
    pub fn capsule_y(half_height: f32, radius: f32, hemi_rings: u32, sectors: u32) -> Self {
        let hemi_rings = hemi_rings.max(3);
        let sectors = sectors.max(8);
        let mut vertices = Vec::new();
        let mut indices = Vec::new();

        // Build latitude rings from top pole (+Y) down to bottom pole (-Y)
        let total_rings = hemi_rings * 2 + 1;
        for r in 0..=total_rings {
            let (y_offset, phi) = if r <= hemi_rings {
                let t = r as f32 / hemi_rings as f32;
                (half_height, t * std::f32::consts::FRAC_PI_2)
            } else {
                let t = (r - hemi_rings - 1) as f32 / hemi_rings as f32;
                (
                    -half_height,
                    std::f32::consts::FRAC_PI_2 + t * std::f32::consts::FRAC_PI_2,
                )
            };
            let v = r as f32 / total_rings as f32;
            for s in 0..=sectors {
                let u = s as f32 / sectors as f32;
                let theta = u * std::f32::consts::TAU;
                let nx = phi.sin() * theta.cos();
                let ny = phi.cos();
                let nz = phi.sin() * theta.sin();
                vertices.push(Vertex {
                    position: [nx * radius, y_offset + ny * radius, nz * radius],
                    normal: [nx, ny, nz],
                    uv: [u, v],
                    color: [1.0; 4],
                });
            }
        }

        let stride = sectors + 1;
        for r in 0..total_rings {
            for s in 0..sectors {
                let i0 = r * stride + s;
                let i1 = i0 + 1;
                let i2 = i0 + stride;
                let i3 = i2 + 1;
                indices.extend_from_slice(&[i0, i1, i2, i1, i3, i2]);
            }
        }

        Self::from_parts(vertices, indices)
    }

    /// Generates an upward-facing ground plane on `y = 0`.
    pub fn plane(half_size: f32) -> Self {
        let vertices = vec![
            Vertex {
                position: [-half_size, 0.0, half_size],
                normal: [0.0, 1.0, 0.0],
                uv: [0.0, 1.0],
                color: [1.0; 4],
            },
            Vertex {
                position: [half_size, 0.0, half_size],
                normal: [0.0, 1.0, 0.0],
                uv: [1.0, 1.0],
                color: [1.0; 4],
            },
            Vertex {
                position: [half_size, 0.0, -half_size],
                normal: [0.0, 1.0, 0.0],
                uv: [1.0, 0.0],
                color: [1.0; 4],
            },
            Vertex {
                position: [-half_size, 0.0, -half_size],
                normal: [0.0, 1.0, 0.0],
                uv: [0.0, 0.0],
                color: [1.0; 4],
            },
        ];
        Self::from_parts(vertices, vec![0, 1, 2, 0, 2, 3])
    }
}

/// Surface material properties.
#[derive(Debug, Clone, Copy)]
pub struct MaterialData {
    pub base_color: [f32; 4],
    pub roughness: f32,
    pub metallic: f32,
}

impl Default for MaterialData {
    fn default() -> Self {
        Self {
            base_color: [0.85, 0.85, 0.88, 1.0],
            roughness: 0.65,
            metallic: 0.1,
        }
    }
}

impl MaterialData {
    pub const fn color(r: f32, g: f32, b: f32) -> Self {
        Self {
            base_color: [r, g, b, 1.0],
            roughness: 0.6,
            metallic: 0.1,
        }
    }
}

/// Loads all meshes from a `.glb` / `.gltf` file into a single merged normalized `CpuMesh`
/// (preserving per-primitive PBR `base_color_factor` in vertex colors and baking node transforms).
pub fn load_gltf_merged(path: impl AsRef<Path>, target_max_extent: Option<f32>) -> Result<CpuMesh, String> {
    let path_ref = path.as_ref();
    let (doc, buffers, _images) =
        gltf::import(path_ref).map_err(|e| format!("Failed to load glTF {}: {e}", path_ref.display()))?;

    let mut vertices = Vec::new();
    let mut indices = Vec::new();

    fn visit_node(
        node: gltf::Node<'_>,
        parent_mat: Mat4,
        buffers: &[gltf::buffer::Data],
        vertices: &mut Vec<Vertex>,
        indices: &mut Vec<u32>,
    ) {
        let local = Mat4::from_cols_array_2d(&node.transform().matrix());
        let world = parent_mat * local;
        let normal_mat = glam::Mat3::from_mat4(world).inverse().transpose();

        if let Some(mesh) = node.mesh() {
            for prim in mesh.primitives() {
                let reader = prim.reader(|buf| Some(&buffers[buf.index()]));
                let Some(pos_iter) = reader.read_positions() else {
                    continue;
                };
                let positions: Vec<[f32; 3]> = pos_iter.collect();
                let normals: Vec<[f32; 3]> = reader
                    .read_normals()
                    .map(|it| it.collect())
                    .unwrap_or_else(|| vec![[0.0, 1.0, 0.0]; positions.len()]);
                let uvs: Vec<[f32; 2]> = reader
                    .read_tex_coords(0)
                    .map(|tc| tc.into_f32().collect())
                    .unwrap_or_else(|| vec![[0.0, 0.0]; positions.len()]);
                let vcolors: Vec<[f32; 4]> = reader
                    .read_colors(0)
                    .map(|c| c.into_rgba_f32().collect())
                    .unwrap_or_else(|| vec![[1.0, 1.0, 1.0, 1.0]; positions.len()]);

                let pbr = prim.material().pbr_metallic_roughness();
                let base_color = pbr.base_color_factor();

                let base_vertex = vertices.len() as u32;
                for i in 0..positions.len() {
                    let wp = world.transform_point3(Vec3::from_array(positions[i]));
                    let wn = (normal_mat * Vec3::from_array(normals[i])).normalize_or_zero();
                    let vc = vcolors[i];
                    let color = [
                        vc[0] * base_color[0],
                        vc[1] * base_color[1],
                        vc[2] * base_color[2],
                        vc[3] * base_color[3],
                    ];
                    vertices.push(Vertex {
                        position: wp.to_array(),
                        normal: if wn.length_squared() > 1e-6 {
                            wn.to_array()
                        } else {
                            [0.0, 1.0, 0.0]
                        },
                        uv: uvs[i],
                        color,
                    });
                }

                if let Some(idx_iter) = reader.read_indices() {
                    for idx in idx_iter.into_u32() {
                        indices.push(base_vertex + idx);
                    }
                } else {
                    for i in 0..positions.len() as u32 {
                        indices.push(base_vertex + i);
                    }
                }
            }
        }

        for child in node.children() {
            visit_node(child, world, buffers, vertices, indices);
        }
    }

    for scene in doc.scenes() {
        for node in scene.nodes() {
            visit_node(node, Mat4::IDENTITY, &buffers, &mut vertices, &mut indices);
        }
    }

    if vertices.is_empty() {
        return Err(format!("glTF {} contained no geometry", path_ref.display()));
    }

    // Center mesh around origin and optionally normalize its max dimension
    let mut min_p = Vec3::splat(f32::MAX);
    let mut max_p = Vec3::splat(f32::MIN);
    for v in &vertices {
        let p = Vec3::from_array(v.position);
        min_p = min_p.min(p);
        max_p = max_p.max(p);
    }
    let center = (min_p + max_p) * 0.5;
    let extent = (max_p - min_p).max_element().max(1e-5);
    let scale = target_max_extent.map(|t| t / extent).unwrap_or(1.0);

    for v in &mut vertices {
        let p = (Vec3::from_array(v.position) - center) * scale;
        v.position = p.to_array();
    }

    Ok(CpuMesh::from_parts(vertices, indices))
}

/// GPU-uploaded mesh buffers.
pub struct GpuMesh {
    pub vertex_buffer: wgpu::Buffer,
    pub index_buffer: wgpu::Buffer,
    pub index_count: u32,
    pub bounds_radius: f32,
}

/// GPU asset store managing meshes and materials addressed by `approx_core::Handle<T>`.
#[derive(Default)]
pub struct GpuAssets {
    meshes: Vec<GpuMesh>,
    materials: Vec<MaterialData>,
}

impl GpuAssets {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upload_mesh(&mut self, device: &wgpu::Device, mesh: &CpuMesh) -> Handle<MeshAsset> {
        let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("approx_mesh_vb"),
            contents: bytemuck::cast_slice(&mesh.vertices),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let index_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("approx_mesh_ib"),
            contents: bytemuck::cast_slice(&mesh.indices),
            usage: wgpu::BufferUsages::INDEX,
        });
        let idx = self.meshes.len() as u32;
        self.meshes.push(GpuMesh {
            vertex_buffer,
            index_buffer,
            index_count: mesh.indices.len() as u32,
            bounds_radius: mesh.bounds_radius,
        });
        Handle::new(idx, 1)
    }

    pub fn add_material(&mut self, mat: MaterialData) -> Handle<MaterialAsset> {
        let idx = self.materials.len() as u32;
        self.materials.push(mat);
        Handle::new(idx, 1)
    }

    pub fn get_mesh(&self, handle: Handle<MeshAsset>) -> Option<&GpuMesh> {
        self.meshes.get(handle.index as usize)
    }

    pub fn get_material(&self, handle: Handle<MaterialAsset>) -> MaterialData {
        self.materials
            .get(handle.index as usize)
            .copied()
            .unwrap_or_default()
    }
}

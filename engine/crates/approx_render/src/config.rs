use glam::Vec3;

/// Primary rendering mode switchable live at runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderMode {
    /// Perspective-stable 3D pixel art via Cubemap Capture -> Cubemap-Space Shading & Shadows -> World-Space Texel Splatting.
    TexelSplatting,
    /// Standard perspective G-Buffer + stylization pass (useful for A/B comparison & debugging).
    StandardForward,
}

/// Shading model applied per cubemap texel (`TexelSplatting`) or per screen pixel (`StandardForward`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LightingMode {
    Flat = 0,
    Cel = 1,
    QuantizedPbr = 2,
}

/// Built-in 16-color palette presets for pixel-art color quantization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PalettePreset {
    None,
    Pico8,
    GameBoy,
    Sweetie16,
    Endesga16,
}

impl PalettePreset {
    pub const ALL: [PalettePreset; 5] = [
        PalettePreset::None,
        PalettePreset::Pico8,
        PalettePreset::GameBoy,
        PalettePreset::Sweetie16,
        PalettePreset::Endesga16,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::None => "None (Full Color)",
            Self::Pico8 => "PICO-8 (16)",
            Self::GameBoy => "GameBoy (4)",
            Self::Sweetie16 => "Sweetie 16",
            Self::Endesga16 => "ENDESGA 16",
        }
    }

    pub fn colors_linear(self) -> (u32, [[f32; 4]; 16]) {
        let hexes: &[u32] = match self {
            Self::None => return (0, [[0.0; 4]; 16]),
            Self::Pico8 => &[
                0x000000, 0x1D2B53, 0x7E2553, 0x008751, 0xAB5236, 0x5F574F, 0xC2C3C7, 0xFFF1E8,
                0xFF004D, 0xFFA300, 0xFFEC27, 0x00E436, 0x29ADFF, 0x83769C, 0xFF77A8, 0xFFCCAA,
            ],
            Self::GameBoy => &[0x0F380F, 0x306230, 0x8BAC0F, 0x9BBC0F],
            Self::Sweetie16 => &[
                0x1A1C2C, 0x5D275D, 0xB13E53, 0xEF7D57, 0xFFCD75, 0xA7F070, 0x38B764, 0x257179,
                0x29366F, 0x3B5DC9, 0x41A6F6, 0x73EFF7, 0xF4F4F4, 0x94B0C2, 0x566C86, 0x333C57,
            ],
            Self::Endesga16 => &[
                0xE4A672, 0xB86F50, 0x743F39, 0x3F2832, 0x9E2835, 0xE53B44, 0xFB922B, 0xFFE762,
                0x63C64D, 0x327345, 0x193D3F, 0x4F6781, 0xAFBFD2, 0xFFFFFF, 0x2CE8F4, 0x0484D1,
            ],
        };

        let mut out = [[0.0; 4]; 16];
        for (i, &hex) in hexes.iter().enumerate() {
            let r = ((hex >> 16) & 0xFF) as f32 / 255.0;
            let g = ((hex >> 8) & 0xFF) as f32 / 255.0;
            let b = (hex & 0xFF) as f32 / 255.0;
            out[i] = [r.powf(2.2), g.powf(2.2), b.powf(2.2), 1.0];
        }
        (hexes.len() as u32, out)
    }
}

/// Atmospheric sky & global sky-lighting presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkyPreset {
    Day,
    Sunset,
    Dusk,
    Night,
    Overcast,
    Amber,
}

impl SkyPreset {
    pub const ALL: [(&'static str, SkyPreset, &'static str); 6] = [
        ("day", SkyPreset::Day, "Bright crisp daylight sky + warm sun"),
        ("sunset", SkyPreset::Sunset, "Golden hour warm orange horizon"),
        ("dusk", SkyPreset::Dusk, "Violet twilight + cool blue zenith"),
        ("night", SkyPreset::Night, "Moonlit deep indigo night sky"),
        ("overcast", SkyPreset::Overcast, "Soft diffused grey-blue overcast sky"),
        ("amber", SkyPreset::Amber, "Retro stylized warm amber atmosphere"),
    ];
}

/// Procedural atmospheric sky dome & physically-inspired sky-light (hemisphere + horizon + ground bounce).
#[derive(Debug, Clone, Copy)]
pub struct SkyConfig {
    /// When `false`, renders solid `clear_color` (used for empty menu/console void screens).
    pub enabled: bool,
    /// Sun elevation angle in degrees (`-15..=89`).
    pub sun_elevation_deg: f32,
    /// Sun azimuth angle in degrees (`0..=360`).
    pub sun_azimuth_deg: f32,
    /// Sun directional light color (linear RGB).
    pub sun_color: [f32; 3],
    /// Sun directional light intensity.
    pub sun_intensity: f32,
    /// Zenith sky color (top of dome, linear RGB).
    pub zenith_color: [f32; 3],
    /// Horizon sky color (linear RGB).
    pub horizon_color: [f32; 3],
    /// Lower hemisphere ground bounce color (linear RGB).
    pub ground_color: [f32; 3],
    /// Multiplier for sky hemisphere ambient illumination (`0.0..=2.0`).
    pub sky_light_intensity: f32,
    /// Atmospheric distance fog strength (`0.0..=1.0`).
    pub fog_density: f32,
}

impl Default for SkyConfig {
    fn default() -> Self {
        Self::preset(SkyPreset::Day)
    }
}

impl SkyConfig {
    pub fn preset(preset: SkyPreset) -> Self {
        match preset {
            SkyPreset::Day => Self {
                enabled: true,
                sun_elevation_deg: 48.0,
                sun_azimuth_deg: 38.0,
                sun_color: [1.0, 0.95, 0.84],
                sun_intensity: 1.25,
                zenith_color: [0.10, 0.28, 0.68],
                horizon_color: [0.52, 0.72, 0.88],
                ground_color: [0.16, 0.15, 0.14],
                sky_light_intensity: 0.75,
                fog_density: 0.16,
            },
            SkyPreset::Sunset => Self {
                enabled: true,
                sun_elevation_deg: 14.0,
                sun_azimuth_deg: 55.0,
                sun_color: [1.0, 0.52, 0.20],
                sun_intensity: 1.35,
                zenith_color: [0.12, 0.14, 0.34],
                horizon_color: [0.92, 0.42, 0.18],
                ground_color: [0.16, 0.10, 0.08],
                sky_light_intensity: 0.65,
                fog_density: 0.24,
            },
            SkyPreset::Dusk => Self {
                enabled: true,
                sun_elevation_deg: 8.0,
                sun_azimuth_deg: 210.0,
                sun_color: [0.85, 0.45, 0.65],
                sun_intensity: 0.80,
                zenith_color: [0.05, 0.07, 0.22],
                horizon_color: [0.38, 0.22, 0.44],
                ground_color: [0.08, 0.07, 0.12],
                sky_light_intensity: 0.55,
                fog_density: 0.26,
            },
            SkyPreset::Night => Self {
                enabled: true,
                sun_elevation_deg: 35.0,
                sun_azimuth_deg: 140.0,
                sun_color: [0.45, 0.60, 0.95],
                sun_intensity: 0.42,
                zenith_color: [0.012, 0.018, 0.055],
                horizon_color: [0.04, 0.06, 0.14],
                ground_color: [0.02, 0.02, 0.03],
                sky_light_intensity: 0.38,
                fog_density: 0.22,
            },
            SkyPreset::Overcast => Self {
                enabled: true,
                sun_elevation_deg: 60.0,
                sun_azimuth_deg: 20.0,
                sun_color: [0.88, 0.90, 0.94],
                sun_intensity: 0.65,
                zenith_color: [0.30, 0.35, 0.42],
                horizon_color: [0.58, 0.62, 0.68],
                ground_color: [0.18, 0.19, 0.20],
                sky_light_intensity: 0.95,
                fog_density: 0.32,
            },
            SkyPreset::Amber => Self {
                enabled: true,
                sun_elevation_deg: 32.0,
                sun_azimuth_deg: 42.0,
                sun_color: [1.0, 0.68, 0.22],
                sun_intensity: 1.25,
                zenith_color: [0.14, 0.08, 0.03],
                horizon_color: [0.52, 0.28, 0.09],
                ground_color: [0.10, 0.06, 0.03],
                sky_light_intensity: 0.65,
                fog_density: 0.22,
            },
        }
    }

    /// Unit vector pointing **toward** the sun in world space.
    pub fn sun_direction(&self) -> Vec3 {
        let elev = self.sun_elevation_deg.clamp(-15.0, 89.0).to_radians();
        let azim = self.sun_azimuth_deg.to_radians();
        Vec3::new(
            elev.cos() * azim.sin(),
            elev.sin(),
            elev.cos() * azim.cos(),
        )
        .normalize()
    }
}

/// Live-editable renderer configuration (tweakable from code, `approx_console`, or `egui`).
#[derive(Debug, Clone)]
pub struct RenderConfig {
    pub mode: RenderMode,
    /// Resolution of each cubemap face (`64..=512`). Lower = chunkier authentic pixels.
    pub cubemap_resolution: u32,
    /// World-space snap step for the cubemap probe origin (`~0.20 - 0.50m`).
    pub grid_snap_size: f32,
    /// Scale multiplier for world-space splat quads (`~1.10 - 1.25` keeps surfaces watertight).
    pub splat_scale: f32,
    /// Optional gentle surface alignment for well-facing surfaces (`dot > 0.78`), never skews edges.
    pub surface_align_splats: bool,
    pub lighting_mode: LightingMode,
    /// Quantization bands for Cel / QuantizedPbr lighting.
    pub shading_bands: u32,
    /// Perceptually uniform OKLab color-band posterization (matches `dylanebert/texel-splatting`).
    pub oklab_posterize: bool,
    /// Soft screen-space HDR bloom intensity (`0.0..=1.0`).
    pub bloom_intensity: f32,
    /// Directional sun shadow map (2048x2048 3x3 PCF, sampled per texel in cubemap space).
    pub shadows_enabled: bool,
    /// Procedural atmospheric sky dome & sky-light irradiance.
    pub sky: SkyConfig,
    pub outline_enabled: bool,
    /// Relative linearized depth jump threshold for silhouette outlines (`~0.16`).
    pub outline_depth_threshold: f32,
    /// Normal crease threshold for hard-edge outlines (`~0.65`).
    pub outline_normal_threshold: f32,
    pub outline_color: [f32; 3],
    pub palette: PalettePreset,
    pub dithering_strength: f32,
    pub show_grid: bool,
    pub show_debug_lines: bool,
    pub clear_color: [f32; 3],
}

impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            mode: RenderMode::TexelSplatting,
            cubemap_resolution: 256,
            grid_snap_size: 0.0,
            splat_scale: 1.06,
            surface_align_splats: false, // Pure flat cubemap-face quads by default = zero edge artifacts!
            lighting_mode: LightingMode::Cel,
            shading_bands: 6,
            oklab_posterize: true,
            bloom_intensity: 0.24,
            shadows_enabled: true,
            sky: SkyConfig::default(),
            outline_enabled: true,
            outline_depth_threshold: 0.16,
            outline_normal_threshold: 0.65,
            outline_color: [0.06, 0.06, 0.10],
            palette: PalettePreset::None,
            dithering_strength: 0.0,
            show_grid: true,
            show_debug_lines: true,
            clear_color: [0.025, 0.020, 0.014],
        }
    }
}

/// Telemetry emitted per rendered frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct RenderStats {
    pub visible_cubemap_faces: u32,
    pub instances_drawn: u32,
    pub debug_lines_drawn: u32,
}

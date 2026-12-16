use egui::Color32;

/// Customizable retro terminal theme for `approx_console`.
///
/// Defaults to warm amber/orange CRT phosphor (`ConsoleTheme::amber()`), inspired by
/// 1980s electroluminescent terminals (GRiD Compass, monochrome amber monitors, BIOS logs).
/// Any game using `approx_console` can freely customize every color, border, font size,
/// scanline effect, and ASCII banner.
#[derive(Debug, Clone)]
pub struct ConsoleTheme {
    pub bg: Color32,
    pub panel_bg: Color32,
    pub primary: Color32,
    pub bright: Color32,
    pub dim: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub error: Color32,
    pub selection_bg: Color32,
    pub selection_fg: Color32,
    pub border_width: f32,
    pub font_size: f32,
    pub scanlines: bool,
    pub scanline_alpha: u8,
    pub show_telemetry_strip: bool,
    pub fullscreen: bool,
    pub height_fraction: f32,
}

impl Default for ConsoleTheme {
    fn default() -> Self {
        Self::amber()
    }
}

impl ConsoleTheme {
    /// Default warm amber/orange CRT phosphor theme.
    pub fn amber() -> Self {
        Self {
            bg: Color32::from_rgba_unmultiplied(10, 8, 5, 240),
            panel_bg: Color32::from_rgba_unmultiplied(15, 11, 7, 248),
            primary: Color32::from_rgb(255, 162, 36),
            bright: Color32::from_rgb(255, 214, 96),
            dim: Color32::from_rgb(162, 94, 24),
            ok: Color32::from_rgb(255, 198, 66),
            warn: Color32::from_rgb(255, 138, 28),
            error: Color32::from_rgb(255, 76, 48),
            selection_bg: Color32::from_rgb(255, 174, 42),
            selection_fg: Color32::from_rgb(10, 8, 5),
            border_width: 1.0,
            font_size: 13.5,
            scanlines: true,
            scanline_alpha: 18,
            show_telemetry_strip: false,
            fullscreen: false,
            height_fraction: 0.68,
        }
    }

    /// Classic P1 phosphor green terminal theme.
    pub fn green() -> Self {
        Self::from_rgb(64, 240, 112)
    }

    /// Cool cyan/ice terminal theme.
    pub fn cyan() -> Self {
        Self::from_rgb(64, 216, 255)
    }

    /// Minimalist monochrome crisp white theme.
    pub fn mono() -> Self {
        Self::from_rgb(230, 230, 224)
    }

    /// Generates a coherent retro monochrome theme from any primary RGB accent color.
    pub fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        let scale = |v: u8, f: f32| -> u8 { ((v as f32) * f).clamp(0.0, 255.0) as u8 };
        let lift = |v: u8, amt: f32| -> u8 {
            ((v as f32) + (255.0 - v as f32) * amt).clamp(0.0, 255.0) as u8
        };
        let bg = Color32::from_rgba_unmultiplied(
            scale(r, 0.04),
            scale(g, 0.04),
            scale(b, 0.04),
            240,
        );
        let panel_bg = Color32::from_rgba_unmultiplied(
            scale(r, 0.06),
            scale(g, 0.06),
            scale(b, 0.06),
            248,
        );
        let primary = Color32::from_rgb(r, g, b);
        let bright = Color32::from_rgb(lift(r, 0.45), lift(g, 0.45), lift(b, 0.45));
        let dim = Color32::from_rgb(scale(r, 0.58), scale(g, 0.58), scale(b, 0.58));

        Self {
            bg,
            panel_bg,
            primary,
            bright,
            dim,
            ok: bright,
            warn: primary,
            error: Color32::from_rgb(255, 82, 64),
            selection_bg: primary,
            selection_fg: Color32::from_rgb(8, 8, 8),
            border_width: 1.0,
            font_size: 13.5,
            scanlines: true,
            scanline_alpha: 18,
            show_telemetry_strip: false,
            fullscreen: false,
            height_fraction: 0.68,
        }
    }
}

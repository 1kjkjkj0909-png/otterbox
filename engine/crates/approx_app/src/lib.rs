//! Desktop application host (`winit`), camera controllers, `TripleBuffer` render extraction,
//! threaded simulation loop, and optional `egui` live inspector.

pub mod camera;
pub mod debug_ui;
pub mod extract;
pub mod runner;

pub use camera::{FlyCameraController, LiveInput};
pub use debug_ui::{EngineTelemetry, NetTelemetry};
pub use extract::{DebugLinesBuffer, ExtractRenderSystem, RenderExtractSink};
#[cfg(feature = "debug-ui")]
pub use egui;
#[cfg(feature = "debug-ui")]
pub use runner::{OverlayCallback, OverlayContext};
pub use runner::{App, AppConfig, SetupContext};
pub use wgpu;
pub use winit::keyboard::KeyCode;

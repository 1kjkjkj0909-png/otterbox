use crate::assets::GpuAssets;
use crate::config::RenderConfig;
use approx_core::RenderSnapshot;

/// Shared context passed to custom `RenderPassNode` extensions in `RenderGraph`.
pub struct RenderPassContext<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub assets: &'a GpuAssets,
    pub snapshot: &'a RenderSnapshot,
    pub config: &'a RenderConfig,
    pub target_view: &'a wgpu::TextureView,
    pub depth_view: &'a wgpu::TextureView,
    pub width: u32,
    pub height: u32,
}

/// Extensible render pass interface allowing users and plugins to append custom GPU passes
/// to the `approx_render` pipeline without modifying engine internals.
pub trait RenderPassNode: Send {
    fn name(&self) -> &'static str;
    fn enabled(&self, _config: &RenderConfig) -> bool {
        true
    }
    fn execute(&mut self, encoder: &mut wgpu::CommandEncoder, ctx: &RenderPassContext<'_>);
}

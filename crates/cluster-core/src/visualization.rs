//! Cluster visualization system

mod display;
mod renderer;

// Re-export commonly used types for convenience
use crate::models::Layout;
pub use display::{DISPLAY_HEIGHT, DISPLAY_WIDTH};
use embedded_graphics::{pixelcolor::Rgb565, prelude::*};
pub use renderer::ClusterRenderer;

/// Draw a cluster visualization frame
pub fn draw_cluster_frame<D>(display: &mut D, layout: &Layout, frame: u32) -> Result<(), D::Error>
where
    D: DrawTarget<Color = Rgb565>,
{
    let renderer = ClusterRenderer::new();
    renderer.render_frame::<D>(display, layout, frame)
}

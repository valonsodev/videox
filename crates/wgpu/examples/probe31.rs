//! GPU playback, HDR, thumbnail, and stress probe for `wgpu` 31.
use wgpu_video_wgpu::wgpu31 as bridge;

#[cfg(target_os = "linux")]
macro_rules! target_descriptor {
    ($($fields:tt)*) => {
        bridge::wgpu::TextureDescriptor {
            texture_binding_view_dimension: None,
            $($fields)*
        }
    };
}

#[path = "common/probe.rs"]
mod probe;

fn main() -> anyhow::Result<()> {
    probe::run()
}

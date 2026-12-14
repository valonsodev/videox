//! GPU playback, HDR, thumbnail, and stress probe for `wgpu` 30.
use wgpu_video_wgpu::wgpu30 as bridge;

#[cfg(target_os = "linux")]
macro_rules! target_descriptor {
    ($($fields:tt)*) => {
        bridge::wgpu::TextureDescriptor { $($fields)* }
    };
}

#[path = "common/probe.rs"]
mod probe;

fn main() -> anyhow::Result<()> {
    probe::run()
}

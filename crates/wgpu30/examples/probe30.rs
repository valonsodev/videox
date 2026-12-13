use wgpu_video_wgpu30 as bridge;
#[cfg(target_os = "linux")]
macro_rules! target_descriptor {
    ($($fields:tt)*) => { w::TextureDescriptor {  $($fields)* } };
}
include!("../../bridge/probe.rs");

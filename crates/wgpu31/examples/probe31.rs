use wgpu_video_wgpu31 as bridge;
#[cfg(target_os = "linux")]
macro_rules! target_descriptor {
    ($($fields:tt)*) => { w::TextureDescriptor { texture_binding_view_dimension: None, $($fields)* } };
}
include!("../../bridge/probe.rs");

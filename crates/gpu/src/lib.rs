//! Native frame leases. Drop only once the final GPU consumer has retired.
pub use wgpu_video_native::{Device, Frame as FrameLease, GpuFrame, Pixels};

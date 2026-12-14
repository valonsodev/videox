# wgpu-video-wgpu

Negotiate shared GPU devices, import video frames as `wgpu` textures, upload CPU RGBA frames, and blit video frames for [wgpu-video](https://github.com/valonsodev/wgpu-video).

This crate has no default features. Enable `wgpu30`, `wgpu31`, or both, and import `Output`, `Blitter`, and `wgpu` from `wgpu_video_wgpu::wgpu30` or `wgpu_video_wgpu::wgpu31`.

See the [integration guide](https://github.com/valonsodev/wgpu-video/blob/main/docs/integration.md) for device negotiation, fallbacks, texture retirement, and event-loop timing.

# videox-wgpu

Negotiate shared GPU devices, import video frames as `wgpu` textures, upload CPU RGBA frames, and blit video frames for [videox](https://github.com/valonsodev/videox).

This crate has no default features. Enable `wgpu30`, `wgpu31`, or both, and import `Output`, `Blitter`, and `wgpu` from `videox_wgpu::wgpu30` or `videox_wgpu::wgpu31`.

See the [integration guide](https://github.com/valonsodev/videox/blob/main/docs/integration.md) for device negotiation, fallbacks, texture retirement, and event-loop timing.

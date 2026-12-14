# wgpu-video-wgpu

Import video frames as wgpu textures, or upload CPU frames to a device you already own. Enable the `wgpu30` or `wgpu31` feature and import `Output` from the matching module. Both features can be enabled together. Neither is enabled by default.

See the [integration guide](https://github.com/valonsodev/wgpu-video/blob/main/docs/integration.md) for device negotiation, event loop timing and texture lifetime.

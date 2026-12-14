# videox-wgpu

Draw [videox](https://github.com/valonsodev/videox) frames in a `wgpu` render pass. `Output` imports GPU textures or uploads RGBA pixels. Use `Blitter` to draw the texture or sample it in your own shader.

This crate has no default features. Enable `wgpu30`, `wgpu31`, or both, and import `Output`, `Blitter`, and `wgpu` from `videox_wgpu::wgpu30` or `videox_wgpu::wgpu31`.

See the [integration guide](https://github.com/valonsodev/videox/blob/main/docs/integration.md) for device negotiation, fallbacks, texture retirement, and event-loop timing.

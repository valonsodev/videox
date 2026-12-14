# wgpu-video-native

FFmpeg demuxing and decoding, audio resampling, `libass` and bitmap subtitle composition, and platform GPU interop for [wgpu-video](https://github.com/valonsodev/wgpu-video).

The build script uses `pkg-config` to locate FFmpeg, `libass`, and platform graphics libraries (`libplacebo` and Vulkan on Linux, `libplacebo` and D3D on Windows, Metal and Core Image frameworks on macOS). See the [build guide](https://github.com/valonsodev/wgpu-video/blob/main/docs/build.md) for system package names and environment options.

Most applications should depend on `wgpu-video`. This lower-level crate exposes `Source`, `Interrupt`, `Packet`, `Device`, `VideoDecoder`, `AudioDecoder`, and `ThumbnailVideo`, leaving scheduling, clocks, and host synchronization to the caller. Raw FFI bindings stay crate-private.

# videox-native

FFmpeg demuxing and decoding, audio resampling, `libass` and bitmap subtitle composition, and platform GPU interop for [videox](https://github.com/valonsodev/videox).

The build script uses `pkg-config` to locate FFmpeg, `libass`, and platform graphics libraries (`libplacebo` and Vulkan on Linux, `libplacebo` and D3D on Windows, Metal and Core Image frameworks on macOS). See the [build guide](https://github.com/valonsodev/videox/blob/main/docs/build.md) for system package names and environment options.

On Linux, `ash` queries the host Vulkan adapter and creates the logical device. FFmpeg and `libplacebo` borrow that device through the C integration layer. Rust releases both imports before destroying the logical device and dropping the host instance owner. The native backend works independently of `wgpu`.

For NVDEC, Rust loads the CUDA driver on demand with `libloading` and matches the adapter UUID against the process-visible CUDA devices. On Windows, `windows` manages D3D11 and D3D12 objects, shared textures, and fences. On macOS, `objc2` and its framework crates manage Metal textures, VideoToolbox pixel buffers, and Core Image rendering.

Rust owns the audio and RGBA output buffers, subtitle blending on the CPU, thumbnail rotation, presentation timestamps, and hardware decoder fallback. The C layer handles FFmpeg structures and callbacks, `libass`, and `libplacebo`. Native calls still require unsafe code inside the crate.

Most applications should depend on `videox`. This lower-level crate exposes `Source`, `Interrupt`, `Packet`, `Device`, `VideoDecoder`, `AudioDecoder`, and `ThumbnailVideo`, leaving scheduling, clocks, and host synchronization to the caller. Raw FFI bindings stay crate-private.
